# 4alldb wire protocol — version 1

The optional HTTP API has its own contract: [http-api.yaml](http-api.yaml).

Transport: TCP (default `127.0.0.1:16180`), optionally TLS 1.3/1.2 via rustls. Byte order: big-endian.

## Frame
| Offset | Size | Field |
|---|---|---|
| 0 | 1 | type |
| 1 | 4 | request_id (u32; 0 = connection-level) |
| 5 | 4 | payload_length (u32, ≤ 8 388 608) |
| 9 | n | payload (UTF-8 JSON, except DATA = raw bytes) |

Payload larger than 8 MiB → `ERROR PROTO-FRAME` and connection close (no allocation of the declared size).

## Types
| Code | Name | Direction | Payload |
|---|---|---|---|
| 0x01 | HELLO | C→S | `{"protocol":1,"client":"4alldb/0.1","language":"pt-BR"}` |
| 0x02 | HELLO | S→C (ack) | `{"protocol":1,"server":"0.4.0","edition":"Community","language":"pt-BR","auth":["password","token"],"warnings":[]}` |
| 0x03 | AUTH | C→S | `{"user":"admin","password":"…"}` or `{"token":"…"}` |
| 0x10 | QUERY | C→S | `{"text":"FIND …","params":{"y":1965},"verbosity":"brief","format":"json","language":null,"width":null}` |
| 0x20 | DATA | both | raw bytes of a binary (upload after `UPLOAD_READY`; download after `DOWNLOAD_START`) |
| 0x21 | END | both | `{}` (C→S: end of upload) / `{"bytes":N}` (S→C: end of download) |
| 0x22 | UPLOAD_READY | S→C | `{"upload_id":"01J…","resume_offset":0,"max_frame":8388608}` |
| 0x23 | ACK | S→C | `{"confirmed":N}` |
| 0x24 | DOWNLOAD_START | S→C | `{"size":N,"hash":"…","media_type":"…","name":"…"}` |
| 0x25 | RESUME | C→S | `{"upload_id":"01J…"}` (sent instead of new upload) |
| 0x30 | RESULT | S→C | batch: `{"rows":[…]}` (0..n frames) |
| 0x31 | DONE | S→C | final response (see below) |
| 0x40 | ERROR | S→C | error object (see below) |
| 0x50 | CANCEL | C→S | `{}` or `{"reason":"…"}` with the request_id to cancel (see below) |

**CANCEL** (the same request_id as the `QUERY`): during an upload it aborts the upload and the statement answers `BIN-UPLOAD-CANCELLED` carrying the `reason`; while a `FIND` or `CYPHER` runs it is answered `ERROR SRV-CANCELLED` at once and the engine stops at its next check; any other running statement is asked to stop and answers with its own outcome (a write may already have committed). A CANCEL for a request that is no longer running is ignored.

`width` (optional, columns; clamped 20..500): with `format:"text"` the server fits tables to it. Absent = fixed 60-character cell cap.

Order: `HELLO → HELLO(ack) → AUTH → DONE` then any number of `QUERY → [UPLOAD_READY → DATA* → END] → RESULT* → DONE | ERROR`. `HELP` is allowed before AUTH. Requests on one connection are processed in order.

## Final response (DONE)
```json
{"status":"ok","counts":{"matched":3,"returned":3},"elapsed_ms":4.2,
 "warnings":[{"code":"I18N-FALLBACK","message":"…"}],
 "summary":"Found 3 records in books. Best match: Dune (score 0.82).",
 "ids":["01J…"],"plan":null}
```
`status`: `ok` | `cancelled` | `partial` (timeout after some batches). `summary` present at `brief`+. `plan` at `debug`. Field names never change with language (FR-61).

## Error (ERROR)
```json
{"code":"4QL-CYPHER-NO-SELF","message":"The graph statement does not reference self.",
 "line":4,"column":9,"fragment":"MERGE (a:Author …)","hint":"Add a link to the record, e.g. SET self:Book"}
```

## Record layout in rows (`full`)
`{"id","doc":{…},"note":{"text","passages":[{"position","text","source","language"}]},"graph":{"nodes":[…],"relationships":[…]},"binary":{…}|null,"score":0.82|null}`

Numbers are JSON numbers; times are RFC 3339 UTC (FR-62).
