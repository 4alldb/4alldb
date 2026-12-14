# Guide for AI agents

## How to call 4alldb
- Shell access: `4alldb --user U --json -c "<statements>"` with the password in `FOURALLDB_PASSWORD` or `FOURALLDB_TOKEN` for a token. One JSON object per statement on stdout. Exit code 0 ok, 1 statement error (JSON error on stdout), 2 connection/usage error.
- Library (Rust): `fouralldb_client::Client::connect`, `query(text, params, opts)`, `query_with(..., transfers)`.
- Other languages: implement [docs/spec/protocol.md](../spec/protocol.md) (9-byte frames, JSON payloads).

## Always use parameters
Never build statements by concatenating user data. Write `$name` in the text and send values apart:
```sh
4alldb --user agent --json -c 'FIND IN books WHERE DOC.author.name = $a AND NOTE NEAR $q RETURN DOC.title, SCORE LIMIT 5' \
  --param a='"Frank Herbert"' --param q='"politics on a desert planet"'
```
`--param` takes JSON (`--param d='{"title":"Dune"}'`); text that is not JSON is used as a string.

## Response (JSON)
```json
{"status":"ok","counts":{"matched":3,"returned":3},"elapsed_ms":4.2,"warnings":[],
 "summary":"Found 3 records in books. Best match: Dune (score 0.82).",
 "ids":["01J..."],"columns":["DOC.title","SCORE"],"rows":[{"DOC.title":"Dune","SCORE":0.82}]}
```
Field names, error codes, keywords and graph labels never change with the language; only `message`, `summary`, `hint` do. Numbers are JSON numbers; times are RFC 3339 UTC. A missing record is `counts.returned = 0` with warning `REC-NOT-FOUND`, not an error.

## Errors
```json
{"status":"error","code":"4QL-CYPHER-NO-SELF","message":"...","line":4,"column":9,"fragment":"MERGE (a:A)","hint":"..."}
```
Act on `code`; show `message` and `hint` to people.

## Error codes
| Code | Meaning | What to do |
|---|---|---|
| `4QL-SYNTAX-001..005` | syntax (unexpected token, unterminated text, bad character, unknown statement, several statements in one request) | fix the statement at `line:column` |
| `4QL-PARAM-MISSING` | `$name` without a value | send the parameter |
| `4QL-RECORD-MISSING-PART` | DOC, NOTE or GRAPH missing | send all three |
| `4QL-DOC-JSON`, `4QL-DOC-NOT-OBJECT`, `4QL-DOC-RESERVED-KEY`, `4QL-DOC-TOO-LARGE`, `4QL-DOC-LIMIT` | document problems | fix the document |
| `4QL-NOTE-EMPTY` | empty note | write a note |
| `4QL-CYPHER-SYNTAX`, `4QL-CYPHER-UNSUPPORTED`, `4QL-CYPHER-NO-SELF`, `4QL-CYPHER-READONLY` | graph text problems | see cypher-subset.md |
| `4QL-GRAPH-OWNERSHIP`, `4QL-GRAPH-LIMIT`, `4QL-GRAPH-HOPS` | changing another record's node, too many created elements, unbounded path | link instead of changing; narrow the pattern; bound `*1..n` |
| `4QL-COLL-NAME`, `4QL-COLL-EXISTS`, `4QL-COLL-NOT-FOUND`, `4QL-COMPRESSION` | collections | |
| `4QL-PATH`, `4QL-INDEX-EXISTS`, `4QL-INDEX-UNIQUE`, `4QL-INDEX-NOT-FOUND` | indexes | |
| `4QL-ID-INVALID` | not a UUIDv7 | |
| `4QL-UNSAFE-UPDATE`, `4QL-UNSAFE-DELETE` | no ID/WHERE/ALL | add a target |
| `4QL-VERBOSITY`, `4QL-FORMAT`, `4QL-VALUE`, `4QL-PASSWORD-WEAK`, `4QL-EXPLAIN-UNSUPPORTED`, `4QL-HELP-UNKNOWN` | options and values | |
| `REC-NOT-FOUND`, `REC-VERSION-CONFLICT` | records | re-read with GET and retry with the new `IF VERSION` |
| `BIN-NONE`, `BIN-RANGE`, `BIN-RANGE-TRUNCATED` (warning), `BIN-CORRUPT`, `BIN-EXTRACT*` (warnings) | binaries | |
| `BIN-UPLOAD-CANCELLED` | the client stopped the upload; the message names the reason (e.g. the local file path) | fix the path or permissions and run again; nothing was written |
| `AUTH-FAILED`, `AUTH-REQUIRED`, `AUTH-FORBIDDEN`, `AUTH-USER-*`, `AUTH-ROLE`, `AUTH-LAST-ADMIN`, `AUTH-TOKEN-NOT-FOUND`, `AUTH-LITERAL-SECRET` (warning) | access | |
| `PROTO-FRAME`, `PROTO-VERSION` | protocol | |
| `SRV-CANCELLED` | the client cancelled a read | run it again or narrow it |
| `SRV-STORAGE`, `SRV-DISK-FULL`, `SRV-TIMEOUT`, `SRV-RESULT-LIMIT`, `SRV-STATEMENT-LIMIT`, `SRV-CONN-LIMIT`, `SRV-SHUTDOWN` | server | retry later or narrow the query |
| `I18N-FALLBACK`, `GRAPH-ORPHAN-KEPT` | warnings | no action |

## Cancelling
`Client::query_cancellable` (Rust) sends a CANCEL frame when its future completes; a running `FIND` or `CYPHER` answers `SRV-CANCELLED` at once and the connection stays usable. Other statements are asked to stop and answer with their real outcome: read `status` and `counts` before assuming nothing was written. The `4alldb` binary does this on Ctrl-C (exit code 1).

## Insert results
An `INSERT` returns `ids` and one row per record. If a document has a string `title` (else `name`) each row also has `label`; use `ids` for the IDs and `label` only for display.

## Tips
- Use `VERBOSITY quiet` when you only need IDs; `full` to read everything about a record.
- `DESCRIBE collection` shows the fields you can filter on; `HELP statement` shows syntax and an example.
- `NOTE NEAR` returns the best `TOP` (default 100) records; add `MIN SCORE` to drop weak matches. Default mode is hybrid (meaning + words); use `USING LEXICAL` for exact names and codes, `USING VECTOR` for meaning only.
- The embedding model (v2, ADR-0019) is multilingual for Latin-script languages (English and Portuguese are measured, including cross-language queries); other scripts match mainly by shared character parts. Databases with v1 vectors need `REINDEX` (`VEC-STALE-MODEL`).

## Multi-collection statements (FR-66..FR-70)

- `FIND IN * | a, b | 'pat*'` returns one row per match with a `collection` field: `RETURN DOC.x, SCORE, COLLECTION`.
- Mass `UPDATE`/`DELETE` over more than one collection is admin-only and needs `WHERE`. Without `EXPECT n` nothing is written (`extra.dry_run` counts per collection) — send `EXPECT n` to apply, `MAX n` to bound.
- Codes: `4QL-EXPECT-MISMATCH` (count changed, nothing written), `4QL-MAX-AFFECTED`, `4QL-SCOPE-STREAM`; mass `UPDATE`/`DELETE` over `*`/pattern without admin → `AUTH-FORBIDDEN` (`FIND` needs only read).
- `NOTE NEAR` over `*` runs per collection in parallel; `VEC-STALE-MODEL` names collections whose vectors come from an older model (fix: `REINDEX`).
