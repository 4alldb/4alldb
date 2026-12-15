# Operations guide

## Files
| Path | Content |
|---|---|
| `/usr/local/bin/4alldbd`, `/usr/local/bin/4alldb` | server and client |
| `/etc/4alldb.conf` | configuration (an older `/etc/4alldb/4alldbd.toml` is copied to it by the installer) |
| `/etc/4alldb/4alldbd.env` | first-start credentials (root only) |
| `/var/lib/4alldb/` | data: `FORMAT`, `db.redb`, `packs/*.pack`, `index/*.hnsw` |
| `/etc/systemd/system/4alldbd.service` | service unit |

## Configuration
Order of increasing priority: TOML file (`--config`), flags (`--port 16181`, `--data-dir x` or `--key=value`), environment `FOURALLDB_<KEY>`.

| Key | Default | Notes |
|---|---|---|
| `bind` | `127.0.0.1` | any other address requires TLS (`SRV-TLS-REQUIRED`) |
| `port` | `16180` | busy port → `SRV-PORT-IN-USE` with the way to change it |
| `data_dir` | `/var/lib/4alldb` | |
| `default_compression` | `balanced` | for new collections |
| `max_document_size` | `16777216` | bytes |
| `default_language` | `en-US` | server log messages and clients that do not choose |
| `log_level` / `log_format` | `info` / `text` | `json` for log collectors |
| `tls_cert`, `tls_key` | — | PEM files |
| `max_connections` | `64` | extra clients get `SRV-CONN-LIMIT` |
| `query_timeout_secs` | `30` | not applied to binary transfers |
| `slow_query_ms` | `1000` | statements above it are logged (target `slow_query`, values replaced by `?`) and listed by `SHOW SLOW` (admin; only passwords hidden) |
| `slow_query_literals` | `false` | `true` keeps values in the journal; passwords are always hidden |
| `max_statement_bytes` | `1048576` | |
| `max_result_rows` | `100000` | |
| `shutdown_grace_secs` | `10` | |
| `workers` | `0` (all cores) | CPU worker threads |
| `http_port` | — (off) | HTTP API; suggested `16181` |
| `http_max_upload_bytes` | `1073741824` | largest `POST /v1/uploads`; TCP transfers have no limit |
| `http_upload_ttl_secs` | `3600` | unused uploads are deleted after this; at most `31536000` (one year) |

## HTTP API
Off unless `http_port` is set; the contract is [docs/spec/http-api.yaml](../spec/http-api.yaml). It shares `bind`, TLS and `max_connections` with TCP.

```sh
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:16181/v1/server
curl -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"text":"SHOW COLLECTIONS"}' http://127.0.0.1:16181/v1/query
```

- Prefer tokens (`CREATE TOKEN FOR admin`): `Basic` checks the password on every request.
- Behind a reverse proxy: bind on loopback and terminate TLS in the proxy.
- A connection that sends nothing for 10 s is closed.
- Pending uploads live in `<data_dir>/http-uploads` and are deleted on restart.

## Service
```sh
sudo systemctl start|stop|restart|status 4alldbd
journalctl -u 4alldbd -f
```
SIGTERM: no new statements, running ones finish (up to `shutdown_grace_secs`), vector indexes are saved, exit 0.

## First administrator
When the database has no users, the server creates `FOURALLDB_ADMIN_USER` (default `admin`) with `FOURALLDB_ADMIN_PASSWORD` (or the content of `FOURALLDB_ADMIN_PASSWORD_FILE`). Afterwards these variables are ignored; change the password with `ALTER USER admin SET PASSWORD $pw`.

## TLS for remote clients
```toml
bind = "0.0.0.0"
tls_cert = "/etc/4alldb/cert.pem"
tls_key = "/etc/4alldb/key.pem"
```
Clients: `4alldb --host db.example --tls --ca /path/ca.pem`.

The key exchange is the hybrid post-quantum group X25519MLKEM768 (ADR-0045): a recorded session cannot be decrypted later by a quantum computer. A client without that group (an older 4alldb, a generic TLS tool) falls back to X25519 and still connects. The certificate stays classical (ECDSA or RSA, whatever you give it): it only proves who the server is at the time of the handshake. Building 4alldb now needs `cmake` and a C compiler (aws-lc-rs).

## Backup and restore
```sql
BACKUP TO '/var/backups/4alldb/2026-12-09';   -- consistent copy while running; directory must be new or empty
```
```sh
sudo systemctl stop 4alldbd
sudo -u 4alldb 4alldbd restore --from /var/backups/4alldb/2026-12-09 --data-dir /var/lib/4alldb [--force]
sudo systemctl start 4alldbd
```
The restore checks the restored database against the counts in `MANIFEST.json` and prints `Verified: N records match` (or fails with `ADM-RESTORE-MISMATCH`).

The restore verifies every file against `MANIFEST.json` (BLAKE3) before copying.

`COMPACT` frees chunk space but never shrinks `db.redb`. With the server stopped, `4alldbd compact --data-dir /var/lib/4alldb` rewrites the file and prints the size before and after (it fails while a server holds the file).

**Data format.** The current format is 3 (evidence and derived-layer tables, ADR-0044). A data directory or backup in an older format is refused with `SRV-FORMAT-OLDER` and is never modified; there is no migration: run `EXPORT` with the version that wrote it and `IMPORT` into a new data directory. A newer format is refused with `SRV-FORMAT-NEWER`.

## Derived layer
`derive = "suggest"` (default), `"auto"` or `"off"`. Every record write queues one row in `dv_queue` in its own transaction and the server consumes the queue every 250 ms, so a failure in the derived layer never fails a write. In `auto` mode a collection that has doubled in size is re-examined and the rules that qualify mature into the generated graph of later records; `DISCOVER` shows them and `STATS` shows `derive_pending` and `derive_done`. The derived layer is a cache: it never enters `EXPORT` and an `IMPORT` rebuilds it.

## Evidence key
With `evidence = "enforce"` (the default) the first start creates `<data_dir>/evidence/checkpoint.key`: the 32-byte seed of the ML-DSA-65 key that signs checkpoints, in hexadecimal, mode 0600. It is **not** in `db.redb` and `BACKUP` does not copy it, so a backup alone cannot forge a checkpoint. Keep a copy of the key somewhere else: after a restore on another machine without it, a new key is made, and bundles signed by the old one still verify with the old public key. Publish the public key (`EVIDENCE STATUS`, `extra.evidence.public_key`) where your readers trust it; a bundle is only as good as the key it is checked against.

## Maintenance
- `COMPACT` removes chunks no record uses (after deletes, failed uploads) and rewrites pack files.
- `REINDEX [collection]` recomputes vectors with the current embedding model.
- `STATS` shows counters (records, vectors, nodes, chunks, bytes, queries, slow queries, uptime, model).
- Vector indexes switch to HNSW at 20 000 vectors per collection; they are saved every 5 minutes and at shutdown, and rebuilt when the file is missing or stale.

## Upgrading to embedding model v3
Stored vectors of older versions are not compared with new queries: `FIND` warns `VEC-STALE-MODEL`. Take a `BACKUP`, then run `REINDEX` once.

## Limits of version 1
No replication, no encryption at rest, no multi-statement transactions, no resumable uploads in this version (an interrupted upload stores nothing; retry). See docs/decisions/.

## Moving data between versions
`EXPORT TO 'dir'` / `IMPORT FROM 'dir'` (or `4alldbd export|import` offline) rebuild records, links and binaries with new IDs.
