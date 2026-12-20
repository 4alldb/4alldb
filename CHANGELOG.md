## [0.6.3] - 2026-12-20
### Fixed
- A node a user `GRAPH` creates without any relationship (`MERGE (a:Author {name: 'X'})`) is kept
  again: since 0.6.0, rebuilding the generated graph deleted every owned node left without
  relations, including these (0.5.1 kept them). Only a node that loses a generated relation goes.

## [0.6.2] - 2026-12-20
### Fixed
- An English note is tagged `IN_LANGUAGE` again: 0.6.0 dropped "on" from the English function
  words, so short English notes were left without a language.
- `4alldb ingest --codebase` no longer fails on documentation sections: they now link to
  requirements and symbols with `CITES`, since 0.6.0 reserves `MENTIONS` for the note graph. The
  pipeline version is 2, so the next ingest of an indexed repository rewrites it.

### Documentation
- The README example used `MENTIONS`, which a user `GRAPH` cannot create since 0.6.0; it now
  uses `ABOUT`. The 4QL reference lists the labels and relationship types reserved for 4alldb,
  the note graph's included.

### Tests
- The elapsed-time shell test counts only statement timings, and the runaway-query test has a
  5 s limit, so neither fails on a disk whose fsync takes about a second.
- The enterprise dump test counts the note-graph `MENTIONS` apart from the seeded relationships.

## [0.6.1] - 2026-12-20
### Added
- `JOIN` between documents of collections of one database, in one statement:
  `FIND IN orders AS o [LEFT] JOIN customers AS c ON o.DOC.customer = c.DOC.name WHERE c.DOC.active = true`.
  One row per root record, with the matched records of each alias nested under it; `count`,
  `LIMIT` and `EXPECT` count roots. Without masks values match ignoring case, accents, spacing
  and number-as-text (`"10"` = 10, `"007"` ≠ 7); `USING FUZZY` (trigrams) and `USING NEAR`
  (embedding) match approximately, with a score. `UPDATE`/`DELETE` take a JOIN to select the
  root records: a dry run without `EXPECT`, never approximate. `4QL-JOIN-NORMALIZED` warns when
  a match relied on normalization. Up to 4 joins. `PROVE FIND` with a JOIN proves the roots and
  every record they matched in one bundle.
- `D`, `V`, `G` and `B` stand for `DOC`, `NOTE`, `GRAPH` and `BINARY` wherever a statement names a
  part of a record: `INSERT ... D {...} V '...'`, `RETURN D, D.title, V.passages`,
  `WHERE D.year < 1970 AND V NEAR '...' AND G MATCH (...) AND B.size > 0`, `SET D.x = 1`,
  `REMOVE B`, `FETCH B FROM ...`. Columns, JSON and errors keep the long names; command names
  (`GRAPH WRITE`, `CHECK GRAPH`) take no alias.

### Changed
- `WHERE`, `ORDER BY` and `RETURN` read `d.x`, `v`, `g` and `b.x` as the alias: `WHERE D.title = 'x'`
  used to compare a field literally named `D.title` and matched nothing. A top-level field named
  `d`, `v`, `g` or `b` is written `DOC.d`.

### Fixed
- Vector index load no longer runs inside the statement: a collection is loaded once, on a
  background thread, shared by every statement that needs it. A statement that times out or is
  cancelled stops waiting but leaves the load running, so the work is never repeated nor
  duplicated (a 443,792-passage collection took 124-266 s to build and every retry started a new
  build, up to 9 GB of memory).
- The built HNSW graph is saved as soon as it is built, together with the passage texts, and
  graphs saved before are loaded in the background when a database opens: a restart reads the
  file sequentially instead of walking every record on disk to rebuild the word index. The
  periodic save writes only graphs that changed (0.5 rewrote a 522 MB file every 5 minutes).
  Files written by 0.5/0.6.0 still load and are saved again with the texts; 0.5 reading a new
  file rebuilds from the stored vectors.
- Only HNSW builds wait for one another; reading a collection never waits behind the build of
  another one.
- Writes committed while a collection loads are replayed once the load is in.
- `SHOW COLLECTIONS` and the plan's `est_rows` read the per-collection record counter instead of
  copying every record of the collection (O(1) instead of O(N)).
- `record_ids` scans keys only, without copying the documents.
- Every write transaction uses redb quick-repair: reopening after a crash or a killed server is
  near instant (a 4 GB database took 6 to 11 minutes of full repair on a hard disk).
- Shutdown: after the grace period every running statement and index load is asked to stop, and
  the runtime waits at most 5 s for blocking threads, so the service manager no longer kills the
  process mid-work.
- A closing engine waits for its background index loads, so the database file is closed
  cleanly (`database closed` in the log); a process that exited with a load running left the
  file to be repaired.
- `storage convert` accepts a store whose last commit did not save the allocator state (any
  store last written before quick-repair, or just repaired): it records the state with one empty
  commit instead of failing with "Database repair aborted".
- The periodic index save and the derived-layer step run off the connection accept loop.
- Enterprise: opening (or repairing) one database no longer holds the catalog lock, so the other
  databases keep answering; `SHOW DATABASES` no longer opens every database.
- An equality lookup on an index reads only the entries of that value; it walked the whole
  index (443,792 entries to return 7), which took over 30 s on a cold hard disk.
- Note graph maturation stored the corpus size (capped at 50,000) as the record count, so any
  collection past 100,000 records was due again at every worker tick, forever, holding the
  write lock. It now stores the record count, learns on a read snapshot without the write lock,
  stops on shutdown, and reads only the records it samples.
- Secret guard: a multibyte character before `=` (`—`, `“`, an emoji) no longer panics.
- Enterprise: `DROP COLLECTION` scans only the reference rows of the dropped collection's own
  REFERENCES (none for a collection without masks); it read every reference row of the
  database, over 900,000, to drop even an empty collection.

## [0.6.0] - 2026-12-19
### Added
- Automatic note graph generation (ADR-0050, FR-133..FR-140)
  - Mention extraction: gazetteer, Hearst patterns, quotes, acronyms, capitalized phrases
  - Hyponymy: IS_A edges via heuristics patterns (EN/PT)
  - Co-occurrence: PPMI-based RELATED_TO edges per sentence
  - Alias resolution: Fellegi–Sunter blocking + union-find canonicalization
  - Ontology validation: domain/range, cardinality, functional, acyclicity, uniqueness, datatype
  - SHACL-style CHECK GRAPH and SHOW ONTOLOGY commands
  - Deterministic graph generation without LLM/IA/embeddings
  - 88-element cap per record (32 mentions + 16 IS_A + 16 RELATED_TO + 8 ALIAS_OF)
  - Secret guard: credential fields/values never become graph nodes
  - Derive modes: auto/suggest/off
  - Config: `note_graph = "on"/"off"`

### Changed
- Refactored lexical tokenizer with spans/sentences/views
- Refactored ontology: single source of truth for reserved types/labels
- Improved INSERT performance: kg::plan loaded once per statement
- Graph write guards: RESERVED_TYPES enforced in graph write
- Derive step maturation on empty queue (auto mode)

### Fixed
- Dependency alignment across editions
- Registry consistency across en-US/pt-BL catalogs
- Graph regeneration determinism

# Changelog

## [0.5.1] - 2026-12-18

### Fixed
- Storage, `SRV-STORAGE-*` and codebase message keys are at the catalog root in en-US and pt-BR; the CLI banner and server log render the localized storage tolerance warning instead of raw `cli.storage_warning`/`storage.degraded` keys.

## [0.5.0] - 2026-12-18

### Added
- Segmented redb storage backend (`db.redb.d/`): versioned `MANIFEST` with BLAKE3 checksum, fixed-size segments (default 64 MiB), reads and writes across segment boundaries, crash-safe fsync ordering, `LOCK` + lease (host, pid, boot id, TTL/renewal), `STORAGE` layout marker and `4alldbd storage convert` for verified resumable file/segmented conversion.
- Storage layout/tolerance configuration: `[storage] layout`, `segment_mib` and `path`; startup probe measures write+fsync and random-read latency and reports `local`, `degraded` or `remote` with warnings in logs, HELLO, SERVER INFO, STATS and CLI banner.
- Segmented backups and maintenance: `BACKUP`/`RESTORE` copy segments and MANIFEST under write lock with hashes; `COMPACT`, `EXPORT`/`IMPORT`, indexes and evidence operate in the database directory.
- `4alldb ingest --codebase <repo> [--database NAME] [--full] [--since REV] [--dry-run] [--json]`: Git index walk with gix (ignored files respected), tree-sitter symbols for Rust, Python, TypeScript/TSX, JavaScript, Go and Java, dependency/lockfile extraction, Markdown docs, findings and secret redaction, pseudonymized authors (`MARK SECRET`), explicit `NO AUTO` graph relations, idempotent incremental reindexing and SCC-E-style `states` transitions.
- `4alldb --version`/`-V` prints `4allDB <version> <edition>` (`Community` or `Enterprise` from the server handshake; `Community` offline).
- Versioned `deploy/install.sh` and `scripts/release.sh`; all repository shell/Python scripts are localized in en-US and pt-BR (`FOURALLDB_LANG`/locale, lazy `scripts/i18n` catalogs).
- Enterprise edition (distributed separately): per-database `path`/`layout`/`auth=local`, local users/tokens/grants per database, `SHOW DATABASES` path/layout/tolerance, external path switching and safe `DROP DATABASE`.

### Fixed
- Storage lock/lease cleanup on last drop; storage probe classification boundaries tested with exact local/degraded/remote latencies.
- Repository scripts now reject untranslated/missing catalog keys; `.mcp.json` ignored locally.
- Storage/codebase message keys are kept at the catalog root, so the CLI banner and server log render the localized `storage.degraded`/`storage.remote` warning instead of raw `cli.storage_warning`/`storage.degraded` keys.

## [0.4.3] - 2026-12-18

### Changed
- `RETURN` now selects the returned columns at every verbosity level (`quiet`, `brief`, `full`, `debug` and the shell `\x` toggle): rows carry only the requested projections. Only when `RETURN` is omitted do `full`/`debug` return every part of the record; `quiet` keeps count and record IDs. Expanded text renders projected record rows as blocks, so long fields such as `NOTE` are no longer truncated (FR-49, FR-50).

All notable changes of the 4alldb community edition. Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Versions: `0.MINOR` while the storage format (see docs/spec) evolves within a series.

## [0.4.2] - 2026-12-17

### Added
- `4alldb ingest` canonicalization and fingerprints (`PIPELINE_VERSION = 2`): NFC notes, NFKC/folded canonical text, base64/data-URI and ligature cleanup, markdown/TXT segmentation with distinct page numbers, and `DOC.ingest.{version,extractor,mode,quality,text_hash,doc_hash,boilerplate_removed}` metadata (`source.raw_hash` keeps the byte hash).
- Boilerplate/PII cleaning (`--clean=boilerplate|none`, default `boilerplate`): repeated headers/footers, page numbers, copyright lines and e-mail/license watermarks are removed; `--strict` refuses a file with a possible personal watermark.
- Exact duplicate detection for documents and pages (`--dedup=report|skip|off`, default `report`); `skip` stores aliases in `DOC.source.aliases`; textless PDFs are retried with `--ocr`/`--repair`; `--legacy`, `--limit` and `--mode` are honored.
- `DISCOVER ... KIND duplicate_text` (word shingles + MinHash/LSH, `minhash-text-v1`) and `KIND duplicate_page` (`exact-text-v1`) in the derived report.
- `4alldb help [COMMAND]` and `4alldb help ingest`; ingest progress on stderr by default (`--quiet` to silence); `--database` documented for enterprise servers.

### Changed
- `4alldb ingest` loads any regular file: PDF/TXT/MD as text pages/segments and other formats as one record with the original binary attached.
- Indexes on `source.hash`, `ingest.doc_hash` and `ingest.text_hash`; ingest summary reports `duplicates_exact`, `duplicates_near`, `aliases`, `boilerplate_removed`, `quarantined` and `retried`.

### Fixed
- Binary attachments accompany every ingested file, including binary-only formats.
- `--database default` no longer sends `USE` on community servers.

## [0.4.1] - 2026-12-16

### Changed
- CLI `4alldb --help` rewritten in the `psql --help` style: a program header, a `Usage:` block with the four invocation forms (`statements`, `ingest`, `search`, `verify`), options grouped in `General options:`, `Connection options:`, `Output options:` and `Ingest options:` with a fixed description column, plus `Environment:` and `Exit codes:`, all in en-US and pt-BR. The e2e test covers the structure, every documented flag and env var, the alignment column and the absence of ANSI escapes. (Merged from branch `feat/cli-psql-help`, commit 21e812b.)

## [0.4.0] - 2026-12-16

### Added
- Storage data format 3 and the change queue of the derived layer (ADR-0040).
- Evidence system: new `fouralldb-evidence` crate (Merkle log, ML-DSA-65 checkpoints, offline verifier), evidence log in the engine, `PROVE`/`EVIDENCE` statements and the offline `4alldb verify` command (ADR-0034).
- `PROVE INSIGHT`: proved derived-committed insights (level L2d).
- Discovery (`FR-109`): `DISCOVER` and `RELATED` with rules that mature into the generated graph; communities, hotspots and latent links; bridges and rare combinations; bursts, note topics and note affinity; discovery admin. Quality and scale benchmarks for G-D2, G-D4 and NFR-11.
- `GRAPH` is optional; generated and complementary graph (ADR-0041).
- Secret guard for derived data and slow-query-log literals (`MARK SECRET`, `UNMARK SECRET`, `SHOW SECRETS`).
- Post-quantum hybrid key exchange X25519MLKEM768 over TLS (ADR-0045, FR-116).

### Changed
- Embedding model v3 `potion-multilingual-latin-i8` (all Latin pieces, Viterbi segmentation) with the hybrid score `v + 2·l²` (ADR-0033). Stored vectors of older models need `REINDEX` (`VEC-STALE-MODEL`).
- `4alldb ingest` and `4alldb search`: one record per page, search cites file and page.
- Faster inserts in the release build (release gate `scripts/check_release.sh`: server executable < 150 MB, NFR-01).

### Known
- Insert overhead with evidence and derivation measured at +19.4% (NFR-12 not met); `derive` stays `suggest`.

## [0.3.0] - 2026-12-14

### Added
- HTTP API v1 beside the TCP protocol (`hyper`), specified in `docs/spec/http-api.yaml`.
- `4alldb \v` shows server version and edition; the CLI banner shows the edition.

### Changed
- Redundant `_id` dropped from HTTP output where the record already carries it.

### Docs
- Contributor License Agreement published.

## [0.2.0] - 2026-12-14

### Changed
- Release housekeeping: stale entries dropped from the fuzz lockfile and the extract fuzz target fixed.

## [0.1.1] - 2026-12-13

### Added
- First public publication of the community edition (AGPL-3.0-only).

## [0.1.0] - 2026-12-09

First release.

- Records (D, V, G, B) stored atomically; ULID IDs; schemaless JSON with reserved keys, dot paths and secondary indexes.
- Built-in embedding model (potion-base-8M int8 + character n-grams, 256-d), passages of ~200 words, exact search below 20 000 vectors and HNSW above, saved and epoch-checked.
- Cypher subset for record graphs (CREATE, MERGE, MATCH, WHERE, WITH, SET) with ownership, and read-only CYPHER queries with aggregation and bounded paths.
- Binaries of any size streamed with bounded memory: FastCDC chunks, BLAKE3, deduplication, zstd levels none…ultra, parallel compression, range reads, COMPACT.
- Automatic metadata from binaries into D/V/G; extractors for images (EXIF), PDF, audio, ZIP, TAR with time/size limits.
- 4QL with parameters, EXPLAIN, HELP, DESCRIBE, STATS, four verbosity levels, text and JSON output, stable error codes with position and hint.
- Server `4alldbd`: TCP 16180, loopback by default, TLS (rustls), Argon2 passwords, API tokens, roles, connection/statement/result/time limits, slow-query log, graceful SIGTERM, BACKUP and offline restore, systemd unit.
- Client `4alldb` (shell with history and completion, one-shot JSON mode) and async Rust library.
- Messages in en-US and pt-BR.
