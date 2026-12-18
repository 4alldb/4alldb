# Guide for AI agents and agent developers

4allDB is built for deterministic tool use: one request executes one 4QL statement over documents, notes/vectors, graph and binaries, with machine-readable results, stable error codes, parameters and an explicit evidence trail. No LLM or external service is involved in storage, embedding or discovery.

## Interfaces

| Interface | Best for | Entry point |
|---|---|---|
| **CLI, one-shot JSON** | shell tools, pipelines, coding agents | `4alldb --user U --json -c "<statement>"` (password in `FOURALLDB_PASSWORD` or token in `FOURALLDB_TOKEN`) |
| **HTTP API** | remote agents, n8n, MCP gateways, services | `POST /v1/query`, `GET /v1/server`, `POST /v1/uploads`; OpenAPI: [docs/spec/http-api.yaml](../spec/http-api.yaml) |
| **Rust client** | native Rust agents | `fouralldb_client::Client`: `connect`, `query`, `query_with`, `query_cancellable` |
| **Wire protocol** | any other language | [docs/spec/protocol.md](../spec/protocol.md): 9-byte frames, JSON payloads, binary DATA frames |
| **Interactive shell** | people | `4alldb --user admin` |

An MCP server or agent framework can wrap the HTTP API directly: it is stateless (every request carries credentials), uses the same 4QL and JSON envelope as the CLI, and returns the same stable error codes. Enable it with `http_port` in the configuration; use tokens (`CREATE TOKEN FOR admin`) instead of passwords for long-lived agents. See [Operations](../guide/operations.md#http-api).

### CLI one-shot mode

- stdout has one JSON object per statement; errors are also JSON on stdout with non-zero exit code.
- Exit codes: `0` ok, `1` statement error, `2` connection/usage error.
- Useful flags: `--json`, `--lang en-US|pt-BR`, `--host`, `--port`, `--user`, `--token`, `--tls --ca`, `--param NAME=JSON`, `--file`, `--quiet` (ingest).
- A script is split on `;` by the client; the server accepts one statement per request (`4QL-SYNTAX-005` otherwise).
- `4alldb verify bundle.json --key <file|base64>` checks evidence bundles offline: exit `0` verified, `1` refused, `2` usage.

### HTTP quick check

```sh
curl -sS -H "Authorization: Bearer $FOURALLDB_TOKEN" http://127.0.0.1:16181/v1/server
curl -sS -H "Authorization: Bearer $FOURALLDB_TOKEN" -H 'Content-Type: application/json' \
  -d '{"text":"FIND IN manuals WHERE NOTE NEAR $q RETURN DOC.title, SCORE LIMIT 5","params":{"q":"vacation request"}}' \
  http://127.0.0.1:16181/v1/query
```

`GET /v1/server` returns version, edition, user, capabilities and limits. Every request authenticates; `SET` and `USE` are refused. Closing the connection cancels the statement. `FETCH BINARY` without `TO` returns `application/octet-stream`; binary uploads use `POST /v1/uploads` and then `BINARY STREAM $file` with `params.file = "upload:<id>/<name>"`.

## Parameters: always

Never build statements by concatenating user data. Write `$name` in the statement and send values in `params` (HTTP JSON) or `--param name=JSON` (CLI). A value that is not valid JSON is treated as a string; large text can be passed with `--param name=@path/to/file`.

```sh
4alldb --user agent --json -c \
  'FIND IN books WHERE DOC.author.name = $a AND NOTE NEAR $q RETURN DOC.title, SCORE LIMIT 5' \
  --param a='"Frank Herbert"' --param q='"politics on a desert planet"'
```

Passwords must always be parameters (`$pw`); a literal secret is accepted with warning `AUTH-LITERAL-SECRET` and stays in client history/logs.

## Response contract

```json
{
  "status": "ok",
  "counts": {"matched": 3, "returned": 3},
  "elapsed_ms": 4.2,
  "warnings": [],
  "summary": "Found 3 records in books. Best match: Dune (score 0.82).",
  "ids": ["018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27"],
  "columns": ["DOC.title", "SCORE"],
  "rows": [{"DOC.title": "Dune", "SCORE": 0.82}]
}
```

| Field | Meaning |
|---|---|
| `status` | `ok`, `partial` (timeout after some batches), `failed` or `blocked` |
| `counts` | statement counters (`matched`, `returned`, `inserted`, `updated`, `deleted`, `affected`, …) |
| `elapsed_ms` | server-side statement time |
| `warnings` | non-fatal problems: `VEC-STALE-MODEL`, `REC-NOT-FOUND`, `BIN-RANGE-TRUNCATED`, `4QL-HINT-INDEX`, `DRV-SAMPLED`, `I18N-FALLBACK`, … |
| `summary` | one-line human sentence from `brief` up |
| `ids` | new record IDs for `INSERT` (UUIDv7) |
| `columns`, `rows` | tabular result; with `RETURN`, only the requested columns at every verbosity; without `RETURN`, `quiet`/`brief` give IDs/document and `full`/`debug` the whole record |
| `plan` | access path, indexes and cost (`EXPLAIN`, `debug`) |
| `extra` | statement-specific data: `dry_run`, `evidence`, `derived`, `model`, `errors`, … |

Field names, error codes, 4QL keywords, JSON document keys, reserved keys and graph labels never change with `language`; only `message`, `summary` and `hint` are localized (`en-US`, `pt-BR`). Numbers are JSON numbers and times are RFC 3339 UTC. Text and JSON outputs carry the same content.

**Check both counts and warnings.** `counts.matched` is the number of rows that passed `WHERE`; `counts.returned` is what `LIMIT`/`SKIP` delivered. A missing record is not an error: `GET` returns `status: "ok"`, `counts.returned: 0` and warning `REC-NOT-FOUND`. `VEC-STALE-MODEL` means the collection has vectors from an older embedding model; run `REINDEX [collection]` as admin. `4QL-HINT-INDEX` means a filter scanned ≥ 1,000 records without an index.

## Error contract

Every error has a stable `code`, plus `message`, `line`, `column`, `fragment` and `hint` (position fields may be `null` when not applicable).

```json
{
  "status": "error",
  "code": "4QL-CYPHER-NO-SELF",
  "message": "The graph statement does not reference self.",
  "line": 4,
  "column": 9,
  "fragment": "MERGE (a:Author …)",
  "hint": "Add a link to the record, e.g. SET self:Book"
}
```

**Act on `code`, not on the message text.** Show `message`/`hint` to humans; use `code` for branching, retry and telemetry.

| Code family | Examples | Typical recovery |
|---|---|---|
| Syntax/parameters | `4QL-SYNTAX-001..005`, `4QL-PARAM-MISSING`, `4QL-VALUE` | fix the statement at `line:column`; `HELP <statement>` |
| Document/note | `4QL-DOC-JSON`, `4QL-DOC-NOT-OBJECT`, `4QL-DOC-RESERVED-KEY`, `4QL-DOC-TOO-LARGE`, `4QL-DOC-LIMIT`, `4QL-NOTE-EMPTY` | fix JSON / remove reserved `_` top-level key / shorten note |
| Graph | `4QL-CYPHER-SYNTAX`, `4QL-CYPHER-UNSUPPORTED`, `4QL-CYPHER-NO-SELF`, `4QL-CYPHER-READONLY`, `4QL-GRAPH-OWNERSHIP`, `4QL-GRAPH-HOPS`, `4QL-GRAPH-LIMIT`, `4QL-GRAPH-REQUIRED`, `GRF-FORBIDDEN` | reference `self`, link instead of modifying another record's node, bound paths `*1..n`, reduce pattern |
| Collections/indexes | `4QL-COLL-NAME`, `4QL-COLL-EXISTS`, `4QL-COLL-NOT-FOUND`, `4QL-PATH`, `4QL-INDEX-EXISTS`, `4QL-INDEX-UNIQUE`, `4QL-INDEX-NOT-FOUND` | create collection/index first or use `IF NOT EXISTS` |
| Writes/safety | `4QL-UNSAFE-UPDATE`, `4QL-UNSAFE-DELETE`, `4QL-EXPECT-MISMATCH`, `4QL-MAX-AFFECTED`, `4QL-SCOPE-STREAM`, `REC-VERSION-CONFLICT`, `REC-NOT-FOUND` | add `WHERE`/`ID`/`ALL`; re-run dry-run; re-read with `GET` and retry with `IF VERSION` |
| Vectors/search | `VEC-STALE-MODEL` (warning), `4QL-KIND-COND`, `4QL-KIND-PROJ`, `SRV-RESULT-LIMIT`, `SRV-TIMEOUT`, `SRV-CANCELLED` | `REINDEX`; use right system-table columns; narrow `WHERE`/`LIMIT` |
| Binaries | `BIN-NONE`, `BIN-RANGE`, `BIN-RANGE-TRUNCATED` (warning), `BIN-CORRUPT`, `BIN-EXTRACT*` (warnings), `BIN-UPLOAD-CANCELLED` | check `_binary`/`FIND BINARIES`; retry upload with existing local path |
| Auth/role | `AUTH-REQUIRED`, `AUTH-FAILED`, `AUTH-FORBIDDEN`, `AUTH-LITERAL-SECRET` (warning) | refresh token/credentials; use parameter for password |
| Discovery/evidence | `DRV-DISABLED`, `DRV-SAMPLE-SMALL`, `DRV-RULE-NOT-FOUND`, `EVD-DISABLED`, `EVD-NOT-FOUND`, `EVD-TOMBSTONED`, `EVD-SCOPE`, `EVD-PROOF-TOO-LARGE`, `EVD-HASH-MISMATCH` | enable feature, adjust scope, refresh evidence state |
| Limits/server | `SRV-TIMEOUT`, `SRV-RESULT-LIMIT`, `SRV-STATEMENT-LIMIT`, `SRV-CONN-LIMIT`, `SRV-DISK-FULL`, `SRV-SHUTDOWN` | narrow query, paginate, retry with backoff |

Full list with meanings: [4QL reference: Error codes](4ql-reference.md#25-error-codes).

## Retrieval recipes

### Hybrid, lexical and vector search

```sql
FIND IN books
  WHERE DOC.year >= 1960
    AND NOTE NEAR "politics on a desert planet" MIN SCORE 0.25 TOP 100
  RETURN DOC.title, DOC.author.name, SCORE
  ORDER BY SCORE DESC
  LIMIT 5;
```

- Default `NOTE NEAR` is **HYBRID**: `vector + 2 × lexical²` (so it equals `VECTOR` when no word is shared). Use `MIN SCORE` to drop weak matches (around 0.2-0.3 for short notes; lower for cross-language queries) and `TOP k` to keep the k best records among those matching the rest of the `AND` (default 100). `LIMIT` cuts the final result.
- **`USING LEXICAL`** uses BM25 and returns only records sharing a word: use it for names, codes, identifiers and exact terminology.
- **`USING VECTOR`** ranks by cosine of the best passage: use it for concepts and paraphrases, not for verifying that a name exists.
- Query text is embedded once per statement. `NOTE NEAR` over `*` searches collections in parallel.
- The built-in model is v3 (`potion-multilingual-latin-i8`, 256-d), CPU-only and offline. It handles Latin-script languages (English and Portuguese are measured; cross-language queries work with lower scores). Other scripts match mostly by character parts. Vectors from older models produce `VEC-STALE-MODEL` and are skipped until `REINDEX`.

### Combine document, vector, graph and binary in one `WHERE`

```sql
FIND IN library
  WHERE DOC.tags CONTAINS 'science fiction'
    AND NOTE NEAR $q MIN SCORE 0.2
    AND GRAPH MATCH (self)-[:WRITTEN_BY]->(:Author {name: $author})
    AND BINARY.size < 5000000
  RETURN DOC.title, SCORE, BINARY.name
  ORDER BY SCORE DESC LIMIT 10;
```

Conditions combine with `NOT` > `AND` > `OR` and parentheses. Paths with dots traverse arrays (`author.name` matches any element). Comparison between different types is false, not an error. Supported: comparisons, `IN [...]`, `CONTAINS`, `EXISTS`, `NOTE NEAR`, `GRAPH MATCH`, `ID =`, `META.*`, `BINARY.*`.

### Graph and cross-collection queries

```sql
-- read-only graph query with aggregation and bounded paths
CYPHER $$ MATCH (b:Book)-[:WRITTEN_BY]->(a:Author)
          RETURN a.name, count(b) AS books
          ORDER BY books DESC LIMIT 10 $$;

-- graph predicate over records
FIND IN films
  WHERE GRAPH MATCH (self)-[:BASED_ON]->(:Book)-[:WRITTEN_BY]->(:Author {name: $name})
  RETURN DOC.title;

-- cross-collection vector search: comparable SCORE, collection column
FIND IN * WHERE NOTE NEAR $q MIN SCORE 0.25
  RETURN DOC.title, COLLECTION, SCORE ORDER BY SCORE DESC LIMIT 20;
```

`CYPHER` is read-only; write graph elements through the record's `GRAPH` part or `GRAPH WRITE` (admin/write rules apply). Supported clauses/functions: [docs/spec/cypher-subset.md](../spec/cypher-subset.md). Any unsupported feature is rejected with `4QL-CYPHER-UNSUPPORTED` naming it.

### Inspect before guessing

```sql
SHOW COLLECTIONS;
DESCRIBE books;
HELP FIND;
HELP GRAPH WRITE;
EXPLAIN FIND IN books WHERE DOC.year = 1965;
FIND INDEXES WHERE collection = 'books';
FIND PASSAGES WHERE record = $id;
FIND BINARIES WHERE media_type = 'application/pdf' ORDER BY size DESC LIMIT 10;
```

`DESCRIBE` returns observed fields, counts, indexes and a sample. `EXPLAIN` shows the access path (`index_lookup` or scan), estimated cost and the index chosen. `FIND <kind>` reads system tables `COLLECTIONS`, `BINARIES`, `INDEXES`, `NODES`, `RELATIONSHIPS`, `PASSAGES`, `CHUNKS`.

## Ingest files with citations

```sh
4alldb --user agent ingest ~/manuals --collection manuals --json
4alldb --user agent search manuals "how to request vacation" --mode hybrid --limit 5
```

- PDF, TXT and MD become **one record per page** with `DOC.source.{name,path,hash}`, `DOC.page`, `DOC.pages`, `DOC.records`; the page text is the `NOTE`, a `PAGE_OF` edge links to a `Document` node, and the original file is attached on the first record.
- Other files become one record with the binary and automatic metadata.
- Idempotent by BLAKE3 file hash: already stored content is skipped; interrupted loads are completed; changed content at the same path replaces the old. `--dry-run` reports without writing. `--ocr` reads scanned pages with `pdftoppm` + `tesseract`. `--no-binary` skips attaching the original.
- `search` prints `file:page  (score)` and a text snippet; with `--json` it emits `{file, page, score, snippet}`. Use `--mode lexical` for exact terms.

**Write hygiene:** ignore hidden entries/symlinks (the CLI does); prefer `--dry-run` first on large folders; check counts `files`, `records`, `skipped`, `textless`, `failed`, `ignored`.

## Writes and safety

```sql
-- atomic batch (all or none)
INSERT INTO books
  DOC $d1 NOTE $n1 GRAPH $g1,
  DOC $d2 NOTE $n2 GRAPH $g2;

-- optimistic concurrency
UPDATE books ID $id IF VERSION 3 SET DOC.checked = true;

-- single-collection WHERE applies immediately; EXPECT verifies inside the lock
UPDATE books WHERE DOC.year < 1900 SET DOC.archived = true EXPECT 2 MAX 100;

-- multi-collection writes are dry-run without EXPECT
UPDATE * WHERE DOC.archived = true SET DOC.hidden = true;              -- reports extra.dry_run, writes nothing
UPDATE * WHERE DOC.archived = true SET DOC.hidden = true EXPECT 12;    -- commits exactly 12 or aborts
```

- `UPDATE`/`DELETE` without `ID`/`WHERE`/`ALL` fail (`4QL-UNSAFE-UPDATE`/`4QL-UNSAFE-DELETE`).
- `EXPECT n`: count is re-checked inside the write lock; mismatch aborts everything (`4QL-EXPECT-MISMATCH`). `MAX n` caps affected rows (`4QL-MAX-AFFECTED`, default 1,000).
- `IF VERSION n` returns `REC-VERSION-CONFLICT` if someone else updated the record; `GET` again and retry.
- `GRAPH ... REQUIRE MATCH` turns a missing MATCH target into `4QL-GRAPH-REQUIRED` and stores nothing, instead of storing with `4QL-GRAPH-NO-MATCH`.
- One statement is atomic; multi-record `INSERT`, mass `UPDATE`/`DELETE` and single-record writes are all-or-nothing.
- Binaries use `BINARY STREAM` (client reads the local path) or the HTTP upload flow; `FETCH BINARY [RANGE a..b] [TO 'file']`; `UPDATE ... REMOVE BINARY` removes the file and its automatic metadata.
- Mass writes and `FORCE` emit an audit log line with user, role, kind, collections, affected count and dry-run flag, never the values.

## Discovery and derived relationships

```sql
DISCOVER ON books KIND community TOP 10;
DISCOVER ON books KIND duplicate;
RELATED TO books ID $id TOP 5;
DISCOVER ON books KIND bridge;
```

- `DISCOVER [ON c] [KIND k] [TOP n]` returns deterministic statistical/graph/vector insights: `entity`, `property`, `identifier`, `date`, `reference`, `text`, `dependency`, `cooccurrence`, `anomaly`, `burst`, `community`, `hotspot`, `link`, `bridge`, `topic`, `affinity`, `duplicate`. Each row carries `id`, `collection`, `kind`, `subject`, `score`, `support`, `state`, `method`, `method_version`, `as_of` and a localized `explanation`.
- `RELATED TO c ID $id [TOP k]` returns related records with `via` (shared entities/references) and weight; rare entities count more than hubs.
- The derived layer is a rebuildable cache: `WITH DERIVED` overlays implied `HAS_<FIELD>` links only for one query; `SHOW GRAPH RULES`, `DERIVE STATUS`, `DERIVE REBUILD`, `PIN`/`DROP GRAPH RULE`, `REGENERATE GRAPH` manage rules. Nothing is written to records, user graph or evidence log.
- `PROVE INSIGHT <id|$param> ON <collection>` returns a verified evidence bundle (scope `derived-committed`) that the engine produced that insight with that method from the data at that tree state; it does not claim truth or causality.
- Secret-looking fields are closed automatically (`MARK/UNMARK/SHOW SECRETS`): they never enter generated graph, derived layer, insights or logs. `derive` can be `off`, `suggest` (default) or `auto`. A collection under 30 records gets `DRV-SAMPLE-SMALL`; a pass is capped at 50,000 records (`DRV-SAMPLED`).

## Evidence for agents

```sql
EVIDENCE STATUS;                                  -- public key, tree size, checkpoints
PROVE RECORD FROM books ID $id WITH PAYLOAD;      -- bundle proving existence + content
PROVE FIND IN books WHERE DOC.year = 1965 LIMIT 5;-- one inclusion proof per row (max 100)
PROVE ABSENCE RECORD FROM books ID $id;           -- tombstone proof that it existed and was deleted
```

The response carries the bundle in `extra.evidence`. Persist it and verify offline:

```sh
4alldb verify bundle.json --key public_key.txt   # 0 verified, 1 refused, 2 usage
```

What evidence commits to: collection, ID, `_version`, timestamps, canonical RFC 8785 JSON, NFC note, owned graph, binary hash/metadata. It does **not** include vectors or the derived layer, and it proves existence/absence, not that content is true, nor that the log holds every record written while evidence was off. `EVIDENCE CHECK` recomputes every hash and the whole tree; `EVIDENCE CHECKPOINT` (admin) signs the current root. Keep the evidence key outside `BACKUP` (the backup does not include it). Details: [4QL reference: Evidence](4ql-reference.md#29-evidence), [operations: Evidence key](operations.md#evidence-key).

## Cancellation, timeouts and limits

- `Client::query_cancellable` (Rust) and Ctrl-C in the CLI send `CANCEL`; a running `FIND`/`CYPHER` answers `SRV-CANCELLED` immediately and the connection stays usable. Other statements stop at the next check and answer with their real outcome: a write may already have committed; read `status` and `counts`.
- A client disconnect cancels a running statement; closing an HTTP request cancels it too.
- Defaults (configurable): statement ≤ 1 MiB, document ≤ 16 MiB with 10,000 fields and depth 64, note ≤ 1 MiB, result ≤ 100,000 rows, query timeout 30 s, graph ≤ 10,000 created elements, variable path ≤ 10 hops, `MAX` default 1,000, `TOP` default 100. See [Limits and defaults](4ql-reference.md#26-limits-and-defaults).
- Binary transfers are bounded-memory streams; HTTP uploads have TTL and size caps. `SHOW SLOW` lists slow statements with secrets redacted; the journal masks values unless `slow_query_literals` is enabled (passwords are always hidden).

## Practical tips

- Use `VERBOSITY quiet` for count and IDs (or the `RETURN` fields without summary), `brief` for selected columns, `full` for whole records or expanded `RETURN` fields, `debug` for plans/timings.
- Use `--json` or HTTP for agents; parse `status`, `counts`, `warnings`, `rows`, `extra`; branch on `code`.
- Prefer `ORDER BY ID` when paginating with `SKIP`; without it order is only stable within one collection/query.
- Use `NOTE NEAR ... USING LEXICAL` for exact names and identifiers, `USING HYBRID` as default, `USING VECTOR` for pure meaning.
- Index document paths you filter often (`CREATE INDEX ON c (path)`); check `EXPLAIN`.
- Treat `REC-NOT-FOUND` and warnings as data to inspect, not exceptions.
- Never log tokens/passwords; use parameters and `FOURALLDB_TOKEN`/`FOURALLDB_PASSWORD`.

## Related documents

- [4QL reference](4ql-reference.md): all statements, conditions, error codes, limits, evidence, discovery
- [HTTP API contract](../spec/http-api.yaml) · [Wire protocol](../spec/protocol.md)
- [Operations](operations.md): configuration, TLS, HTTP API, backup/restore, limits
- [Documentation hub](../README.md)
