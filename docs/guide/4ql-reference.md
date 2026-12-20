# 4QL reference

Complete reference of the 4QL language and of the 4alldb commands.

Covers every statement the server accepts, every clause and modifier, the automatic behaviour behind each part of a record, the error codes, the limits and the client commands.
Formal grammar: [docs/spec/4ql.ebnf](../spec/4ql.ebnf) (ISO 14977).
Wire protocol: [docs/spec/protocol.md](../spec/protocol.md). Cypher subset: [docs/spec/cypher-subset.md](../spec/cypher-subset.md).
Guide for AI agents: [docs/guide/agents.md](agents.md). Operations: [docs/guide/operations.md](operations.md).

Version 1: 2026-12-09.

## Contents

1. [Lexical rules](#1-lexical-rules)
2. [Statement anatomy](#2-statement-anatomy)
3. [Record model](#3-record-model)
4. [Collections](#4-collections)
5. [Indexes](#5-indexes)
6. [INSERT](#6-insert)
7. [GET](#7-get)
8. [FIND IN (records)](#8-find-in-records)
   - [8b. JOIN](#8b-join)
9. [FIND kinds (system tables)](#9-find-kinds-system-tables)
10. [UPDATE](#10-update)
11. [DELETE](#11-delete)
12. [FETCH BINARY](#12-fetch-binary)
13. [GRAPH WRITE](#13-graph-write)
14. [CYPHER](#14-cypher)
15. [Administrator account](#15-administrator-account)
16. [Tokens](#16-tokens)
17. [Session settings](#17-session-settings)
18. [Administration](#18-administration)
    - [EXPORT and IMPORT](#18b-export-and-import)
19. [Conditions](#19-conditions)
20. [RETURN, ORDER BY, SKIP, LIMIT](#20-return-order-by-skip-limit)
21. [Scopes and mass writes](#21-scopes-and-mass-writes)
22. [Binary storage](#22-binary-storage)
23. [Authentication](#23-authentication)
24. [Output, verbosity and language](#24-output-verbosity-and-language)
25. [Error codes](#25-error-codes)
26. [Limits and defaults](#26-limits-and-defaults)
27. [Client commands](#27-client-commands)
28. [Statement index](#28-statement-index)
29. [Evidence](#29-evidence)
30. [Discovery](#30-discovery)

Statements are grouped by the object they act on. Every statement lists its syntax, its semantics, its privileges, its error codes and at least one runnable example.

## 1. Lexical rules

| Element | Rule |
|---|---|
| Keywords | Case-insensitive (`find`, `FIND`, `Find`). Written in upper case in this document. |
| Names | Collections, indexes, users and fields keep their case. `(letter or _)` then `letter`, `digit` or `_`; at most 64 characters. |
| `'single'` strings | A quote inside is doubled: `'Frank''s book'`. |
| `"double"` strings | JSON escapes (`\"`, `\n`, `\u00e9`). |
| `$$ ... $$` | Raw text with no escapes: Cypher, long notes, long documents. |
| JSON values | Written inline after `DOC`, `REPLACE DOC` or `=`: `DOC {"a": [1, 2], "b": null}`. Must follow RFC 8259. |
| Numbers | `1`, `-7`, `1.5`, `-0.25`. Exponents are accepted inside JSON values. |
| Parameters | `$name`; the value travels apart from the statement text. Never build a statement by concatenating user data. |
| Comments | `--` to the end of the line. |
| Statement separator | `;`. A client may send a script; it splits the text on `;` and sends one statement per request. The server parses exactly one statement per request (`4QL-SYNTAX-005`). |

A parameter whose value is too large for one command-line argument (about 128 KiB) can be read from a file with `4alldb --param name=@path/to/file`; the file's text is the value, always a string.

Use a parameter for a password: a literal secret is accepted but answered with the warning `AUTH-LITERAL-SECRET`, and the text stays in client history and logs.

## 2. Statement anatomy

```
[EXPLAIN] <statement> [VERBOSITY quiet|brief|full|debug] [LANGUAGE 'tag'] [FORMAT text|json]
```

| Element | Position | Effect |
|---|---|---|
| `EXPLAIN` | prefix | Returns the plan instead of running the statement: access path (index or scan), estimated cost, filters, candidate count. Not accepted on statements that cannot be planned (`4QL-EXPLAIN-UNSUPPORTED`). |
| `VERBOSITY` | suffix | Per-statement output level (section 24). Overrides the session default. |
| `LANGUAGE` | suffix | Message language of this response (`en-US`, `pt-BR`). |
| `FORMAT` | suffix | `text` (tables; default in the shell) or `json` (default in the client library). Both carry the same content. |

The suffix options may appear in any order and at most once each. `SET VERBOSITY`, `SET LANGUAGE` and `SET FORMAT` change the default of the session for every following statement.

```sql
EXPLAIN FIND IN books WHERE DOC.year = 1965 VERBOSITY debug;
GET FROM books ID $id FORMAT json LANGUAGE 'pt-BR';
```

## 3. Record model

A record is the tuple (D, V, G, B). D, V and G are mandatory; B holds zero or one binary.

| Part | Content | Written by |
|---|---|---|
| D | JSON object, no schema, at most 16 MiB by default | user |
| V | The note (UTF-8, not empty) plus one vector per passage | user (note), 4alldb (vectors) |
| G | Cypher statement stored as owned nodes and relationships, anchored on `self` | user |
| B | Optional binary, streamed in chunks | user |

`D`, `V`, `G` and `B` may replace `DOC`, `NOTE`, `GRAPH` and `BINARY` wherever a statement names a part of a record (`INSERT INTO c D {...} V '...'`, `RETURN D, D.title, V`, `WHERE B.size > 0`, `SET D.x = 1`, `REMOVE B`, `FETCH B FROM ...`). Columns and errors keep the long names; command names (`GRAPH WRITE`, `CHECK GRAPH`) take no alias. A top-level field named `d`, `v`, `g` or `b` is written `DOC.d`.

Rules:

- Storing one record is atomic: if any part fails, nothing is stored (FR-03).
- The record ID is time-ordered (UUIDv7, canonical 36-character form) and is returned by every write.
- Reserved top-level document keys, written by 4alldb: `_id`, `_created`, `_updated`, `_version`, `_binary`. Any top-level key that starts with `_` is refused in a user document (`4QL-DOC-RESERVED-KEY`).
- `_id` is the record ID. The row already shows it as `id`, so `doc` and the anchor node in `graph` do not repeat it; `RETURN DOC._id`, `META.id` and Cypher `MATCH (r:Record {_id: ...})` still read it. `_created` and `_updated` are RFC 3339 timestamps in UTC; `_version` starts at 1 and grows on every update; `_binary` holds the automatic metadata of the binary.
- Notes are split into passages of about 200 words with a 20-word overlap; each passage gets one vector. A search scores a record by its best passage.
- Vectors carry the model name and version. Vectors of different model versions are never compared; `REINDEX` regenerates them.
- The graph statement must reference `self` (the anchor node, label `Record`, properties `_id` and `collection`), otherwise it is refused with `4QL-CYPHER-NO-SELF` (FR-18).
- Nodes and relationships created by a statement belong to the record; a node that `MERGE` found and did not create stays shared (FR-20). Other records may match them, never change or delete them (`4QL-GRAPH-OWNERSHIP`).

## 4. Collections

| Statement | Role |
|---|---|
| `CREATE COLLECTION [IF NOT EXISTS] name [COMPRESSION level]` | admin |
| `ALTER COLLECTION name SET COMPRESSION level` | admin |
| `DROP COLLECTION [IF EXISTS] name` | admin |
| `SHOW COLLECTIONS` | read |
| `DESCRIBE name` | read |

`CREATE COLLECTION` stores the collection with its compression level, creation time and record counter. Existing collection: `4QL-COLL-EXISTS`, or no-op with `IF NOT EXISTS`. Invalid name: `4QL-COLL-NAME`. Unknown level: `4QL-COMPRESSION`.

`ALTER COLLECTION ... SET COMPRESSION` changes the level used by the next binary stored in that collection; chunks already stored keep the level they were written with (FR-28).

`DROP COLLECTION` removes the collection, its records, vectors, owned graph data, index entries and chunk references. Missing collection: `4QL-COLL-NOT-FOUND`; with `IF EXISTS` it is a no-op.

`SHOW COLLECTIONS` returns one row per collection with `name`, `records`, `compression` and `created`.

`DESCRIBE name` returns the fields found in the samples, the record count, the secondary indexes and one sample record (FR-48).

```sql
CREATE COLLECTION books COMPRESSION fast;
ALTER COLLECTION books SET COMPRESSION high;
SHOW COLLECTIONS;
DESCRIBE books;
DROP COLLECTION IF EXISTS books;
```

Compression levels: `none`, `fast` (zstd level 3), `balanced` (zstd level 9, default), `high` (zstd level 19), `ultra` (zstd level 22 with long-distance matching).

## 5. Indexes

| Statement | Role |
|---|---|
| `CREATE [UNIQUE] INDEX [name] ON collection (path)` | admin |
| `REBUILD INDEX name ON collection` | admin |
| `DROP INDEX name ON collection` | admin |
| `SHOW INDEXES ON collection` | read |

`path` is a document path such as `isbn` or `author.name`. When the name is omitted it becomes `ix_<path>` with dots replaced by underscores. A reserved path is refused (`4QL-PATH`); a duplicate name is `4QL-INDEX-EXISTS`; a unique index that meets repeated values is `4QL-INDEX-UNIQUE`; an unknown index is `4QL-INDEX-NOT-FOUND`.

`SHOW INDEXES` returns `collection`, `name`, `entries`, `path` and `unique`.

`FIND` uses an index when the condition is an equality or a range on the indexed path; without a usable index it scans the collection. `EXPLAIN` shows the access path chosen (FR-09, FR-45).

```sql
CREATE UNIQUE INDEX isbn_ix ON books (isbn);
CREATE INDEX ON books (author.name);
SHOW INDEXES ON books;
REBUILD INDEX ix_year ON books;
DROP INDEX ix_year ON books;
```

## 6. INSERT

```
INSERT INTO <collection> <record> [, <record> ...]

<record> = DOC <json|$param>
           NOTE <text|$$text$$|$param>
           [GRAPH <cypher|$$cypher$$|$param> [REQUIRE MATCH] [NO AUTO]]
           [BINARY STREAM <file|$param> [COMPRESSION <level>]]
```

| Element | Required | Notes |
|---|---|---|
| `DOC` | yes | Top-level JSON object, no `_` key, at most 16 MiB and 10 000 fields, nesting at most 64 levels |
| `NOTE` | yes | UTF-8 text, 1 byte to 1 MiB; split into passages of ~200 words |
| `GRAPH` | recommended | Cypher text that references `self`; at most 10 000 nodes and relationships created per statement. Without it the generated graph is stored (see below) |
| `BINARY STREAM` | no | Local path read by the client and streamed to the server; `COMPRESSION` overrides the collection level for this file. `_binary.compression` records the level requested; a chunk that was already stored (same content) keeps the level it was first written with, and `_binary.stored_size`/`ratio` describe that stored chunk |

Several records may follow one `INSERT`; the statement is atomic for all of them (all stored or none). Errors: `4QL-DOC-NOT-OBJECT`, `4QL-DOC-JSON`, `4QL-DOC-RESERVED-KEY`, `4QL-DOC-TOO-LARGE`, `4QL-DOC-LIMIT`, `4QL-NOTE-EMPTY`, `4QL-CYPHER-SYNTAX`, `4QL-CYPHER-NO-SELF`, `4QL-GRAPH-LIMIT`, `4QL-COLL-NOT-FOUND`, `4QL-PARAM-MISSING`, `4QL-VALUE`.

Every insert returns the new record IDs, one row per record. When at least one document has a string `title` (else `name`), each row also carries it as `label`, so a multi-record insert is readable (`null` for a record without either). The automatic metadata of the binary is added to D, V and G in the same transaction (section 22).

```sql
INSERT INTO books
  DOC {"title": "Dune", "year": 1965, "tags": ["science fiction"]}
  NOTE "A science fiction novel about politics, religion and ecology on a desert planet."
  GRAPH $$
    SET self:Book
    MERGE (a:Author {name: 'Frank Herbert'})
    CREATE (self)-[:WRITTEN_BY]->(a)
  $$
  BINARY STREAM 'dune_cover.jpg' COMPRESSION fast;

INSERT INTO books
  DOC $doc1 NOTE $note1 GRAPH $graph1,
  DOC $doc2 NOTE $note2 GRAPH $graph2;
```

A `GRAPH` you write must reference `self`, or the statement is refused. Without `GRAPH` the record still gets a graph (`4QL-GRAPH-GENERATED` warns, so you can add one). A one-line `GRAPH $$ SET self:Book $$` is the smallest explicit statement.

**Generated graph (FR-103..FR-105).** Stored in the same transaction, from the record alone, so it exists from the first record of a collection. At most 16 relations per record:

| Source | Result |
|---|---|
| the collection name | label on `self` (only when you set no label) |
| a DOC string, or list item, that is the ID of an existing record | `(self)-[:REFERS_TO {field}]->(that record)` |
| a list of 1-20 short texts, or a short text in a field such as `author`/`autor`, `category`/`categoria`, `city`/`cidade`, `publisher`/`editora` | `(self)-[:HAS_<FIELD>]->(:Entity {key, path})`, the key without accents or case |
| an `http(s)` URL (without credentials) | `(self)-[:LINKS_TO]->(:Domain {host})` |
| the language of the note, when clear | `(self)-[:IN_LANGUAGE]->(:Language {code})` |

A field or value the secret guard flags (credential names, tokens, keys, card numbers) never becomes a node. With a `GRAPH` part the generated part only complements it: whatever you already linked or labelled is not repeated, and `NO AUTO` after the `GRAPH` text turns it off. The anchor keeps `_graph` (`auto`, `user+auto`, `user`) and `_graph_rules`. A change to the DOC, the note or the `GRAPH` recomputes the generated relations; they are protected from `GRAPH WRITE` (`GRF-FORBIDDEN`), and `REFERS_TO`, `LINKS_TO` and `IN_LANGUAGE` are reserved types.

Names the generated graph and the note graph use are reserved: a `GRAPH` you write cannot set the labels `Record` or `Concept` nor create the relationship types `HAS_BINARY`, `OF_TYPE`, `REFERS_TO`, `LINKS_TO`, `IN_LANGUAGE`, `MENTIONS`, `IS_A`, `RELATED_TO` or `ALIAS_OF` (`4QL-VALUE`); choose another name, such as `ABOUT` or `CITES`.

A `GRAPH` text may be followed by `REQUIRE MATCH` (in `INSERT` and `UPDATE ... GRAPH`): if a `MATCH` in it finds nothing the statement fails with `4QL-GRAPH-REQUIRED` and nothing is stored, instead of storing the record with the `4QL-GRAPH-NO-MATCH` warning.

## 7. GET

```
GET FROM <collection> ID <id|$param> [RETURN <items>]
```

Returns one record by ID. Missing record: `4QL-ID-INVALID` for a malformed ID, `REC-NOT-FOUND` for an unknown one. Default `RETURN`: `id` and `doc`.

```sql
GET FROM books ID '018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27';
GET FROM books ID $id RETURN DOC.title, NOTE, BINARY.name;
```

## 8. FIND IN (records)

```
FIND IN <scope>
  [WHERE <condition>]
  [RETURN <items>]
  [ORDER BY <item> [ASC|DESC] [, ...]]
  [SKIP <n>] [LIMIT <n>]
```

`<scope>` is a collection, a list, a quoted pattern or `*` (section 21). Without `WHERE` every record of the scope is a candidate; without `RETURN` the result carries `id` and `doc`; without `ORDER BY` the result is ordered by `SCORE` when a `NOTE NEAR` condition is present, otherwise by ID.

Rows carry `id`, `collection` when the scope is multi, the requested projections and `SCORE`. `SCORE` is the note score (see `NOTE NEAR`), `null` when the statement has no `NOTE NEAR`.

`TOP k` inside `NOTE NEAR` keeps the k best records among those that satisfy the conditions joined to it by `AND` (default 100); `LIMIT` cuts the final result. The planner runs the most selective condition first, and `EXPLAIN` shows the order, the indexes and the estimated cost (FR-45).

```sql
FIND IN books
  WHERE DOC.year < 1970
    AND NOTE NEAR "politics on a desert world" MIN SCORE 0.4 TOP 100
  RETURN DOC.title, SCORE
  ORDER BY SCORE DESC
  LIMIT 10
  VERBOSITY brief;

FIND IN * WHERE DOC.tags CONTAINS 'science fiction'
  RETURN DOC.title, COLLECTION
  ORDER BY COLLECTION, DOC.title
  SKIP 0 LIMIT 20;
```

## 8b. JOIN

```
FIND IN <collection> [AS <alias>]
  { [LEFT] JOIN <collection> [AS <alias>]
      [ON <alias>.DOC.<path> = <alias>.DOC.<path> {AND ...}]
      [USING FUZZY | NEAR [MIN SCORE <n>]] }
  [WHERE ...] [RETURN ...] [ORDER BY ...] [SKIP <n>] [LIMIT <n>]
```

One statement relates the documents of collections of the current database (up to 4 joins). The alias defaults to the collection name and cannot be `D`, `V`, `G`, `B`, `DOC`, `NOTE`, `GRAPH`, `BINARY`, `META`, `ID`, `SCORE`, `COLLECTION` or `OWNER` (`4QL-JOIN-ALIAS-RESERVED`); a self-join needs `AS`. Each `ON` compares the joined collection with the root or one earlier join.

| Topic | Rule |
|---|---|
| Result | one row per root record; the records each alias matched are listed under the alias (`"c": [{"id": ..., "doc": ...}]`). `count`, `SKIP`, `LIMIT`, `EXPECT` and `MAX` count roots |
| Inner / `LEFT` | an inner join drops a root without a match (also through a chain); `LEFT` keeps it with `[]` |
| `WHERE` | each condition joined by `AND` reads one alias: `WHERE o.DOC.total > 100 AND c.DOC.city = 'Rio'`; `OR`/`NOT` across aliases is refused (`4QL-JOIN-WHERE`) |
| `RETURN` | `c` (the default projection of its records), `c.DOC.name`, `c.ID`, `c.SCORE`; without `RETURN c...` the alias is not shown when `RETURN` is present |
| `ORDER BY` | root fields and `SCORE` only (`4QL-JOIN-ORDER`) |
| Matching | case, accents and spacing are ignored; a number equals its canonical text (`10` = `"10"`, `"007"` ≠ 7); arrays match by element; null and absent never match. `4QL-JOIN-NORMALIZED` warns when a match relied on it |
| `USING FUZZY` | similar text (trigrams), `MIN SCORE` 0.6 by default; the score is `c.SCORE` |
| `USING NEAR` | similar meaning (embedding), `MIN SCORE` 0.75 by default |
| Masks (enterprise) | fields declared in masks on both sides match only identical values by their type (`1.0` = `1`); `ON` may be omitted when `REFERENCES` declares the relation (`4QL-JOIN-AMBIGUOUS` when several); `FUZZY`/`NEAR` on them are ignored (`4QL-JOIN-STRICT`); `4QL-JOIN-STRICT-MISS` reports what normalization would have matched |
| Writes | `UPDATE`/`DELETE` take the same clauses and change only the root; without `EXPECT` they are a dry run; `FUZZY`/`NEAR` are refused (`4QL-JOIN-APPROX-WRITE`) |
| Proofs | `PROVE FIND` with a JOIN proves the roots and every record they matched in one bundle |
| Speed | the key index of the joined collection is kept until the next write; the first join after a write reads the whole collection |

```sql
FIND IN orders AS o JOIN customers AS c ON o.DOC.customer = c.DOC.name
  WHERE c.DOC.active = true
  RETURN o.DOC.number, c.DOC.name
  ORDER BY o.DOC.total DESC LIMIT 20;

FIND IN sales AS s LEFT JOIN products AS p ON s.DOC.product = p.DOC.name USING FUZZY
  RETURN s.DOC.product, p.DOC.name, p.SCORE;

UPDATE orders AS o JOIN customers AS c ON o.DOC.customer = c.DOC.name
  WHERE c.DOC.active = false SET DOC.blocked = true EXPECT 3;
```

## 9. FIND kinds (system tables)

```
FIND <kind> [WHERE <condition>] [RETURN <items>] [ORDER BY <item>] [SKIP <n>] [LIMIT <n>]
```

`<kind>`: `COLLECTIONS`, `BINARIES`, `INDEXES`, `NODES`, `RELATIONSHIPS`, `PASSAGES`, `CHUNKS`. It reads one system table instead of records (FR-74, FR-78). These words are contextual: a collection may be named `binaries` without conflict. The statement is read-only and needs the `read` role.

| Kind | Columns |
|---|---|
| `COLLECTIONS` | `name`, `records`, `compression`, `created` |
| `BINARIES` | `hash`, `name`, `media_type`, `size`, `stored_size`, `compression`, `ratio`, `chunks`, `uploaded` |
| `INDEXES` | `collection`, `name`, `entries`, `path`, `unique` |
| `NODES` | `id`, `labels`, `p` (properties) |
| `RELATIONSHIPS` | `id`, `type`, `p` (properties) |
| `PASSAGES` | `record`, `owner`, `pos`, `source` (`user` or `auto`), `lang`, `text`, `model`, `model_version` |
| `CHUNKS` | `hash`, `size`, `stored`, `compressed`, `refcount`, `pack`, `offset` |

Conditions on these tables accept comparisons, `IN`, `CONTAINS` and `EXISTS` on any column. `NOTE NEAR`, `GRAPH MATCH` and `ID =` are refused with `4QL-KIND-COND`, because a system row has no note, no graph and no record ID. Projections of `DOC`, `NOTE`, `NOTE.passages`, `GRAPH` or `BINARY` are refused with `4QL-KIND-PROJ`; ask for column names instead.

```sql
FIND COLLECTIONS;
FIND BINARIES WHERE media_type = 'image/jpeg' RETURN hash, name, size ORDER BY size DESC LIMIT 10;
FIND INDEXES WHERE collection = 'books' RETURN name, entries, unique;
FIND NODES WHERE labels CONTAINS 'Author' RETURN id, labels, p;
FIND RELATIONSHIPS WHERE type = 'WRITTEN_BY' RETURN id, p LIMIT 100;
FIND PASSAGES WHERE source = 'auto' RETURN record, lang, text LIMIT 5;
FIND CHUNKS WHERE refcount > 1 RETURN hash, size, refcount ORDER BY refcount DESC;
```

`PASSAGES.owner` is the record that owns the passage; `source` distinguishes the vectors made from the user note from the vectors made from the automatic binary sentence. `model` and `model_version` let an operator find vectors that `REINDEX` must rebuild.

`CHUNKS.compress` is true when the chunk is stored with zstd; `refcount` is the number of binaries that use the chunk (FR-27). `stored` and `size` are bytes before and after compression.

## 10. UPDATE

```
UPDATE <scope> [IF VERSION <n>]
  <action> [, <action> ...]
  [EXPECT <n>] [MAX <n>]

<action> = SET <DOC|META path> = <value>
         | UNSET <DOC|META path>
         | REPLACE DOC <json|$param>
         | NOTE <text|$$text$$|$param>
         | GRAPH <cypher|$$cypher$$|$param>
         | BINARY STREAM <file|$param> [COMPRESSION <level>]
         | REMOVE BINARY
```

| Element | Effect |
|---|---|
| `SET` | Writes one document path; `META.x` is the same as `DOC._x` (FR-75) and only `_binary` is writable, through the binary actions |
| `UNSET` | Removes one document path; absent path is a no-op |
| `REPLACE DOC` | Replaces the whole user document, keeping the reserved keys |
| `NOTE` | Replaces the note and regenerates every vector of the record |
| `GRAPH` | Replaces the graph data the record owns; nodes shared with other records stay untouched |
| `BINARY STREAM` | Replaces the binary and its automatic metadata (FR-40) |
| `REMOVE BINARY` | Removes the binary, its chunk references and its automatic metadata |
| `IF VERSION n` | Applies only when `_version` equals `n`; otherwise `REC-VERSION-CONFLICT` and nothing is written |
| `EXPECT n` | Verifies the number of affected records inside the write lock; mismatch aborts everything with `4QL-EXPECT-MISMATCH` |
| `MAX n` | Caps the affected records (default 1 000, `4QL-MAX-AFFECTED`) |

`UPDATE` grows `_version` by one and rewrites `_updated` (FR-47). Without `ID`, `WHERE` or `ALL` the statement is refused with `4QL-UNSAFE-UPDATE` (FR-46), which prevents an accidental change of a whole collection.

```sql
UPDATE books ID $id SET DOC.year = 1965, UNSET DOC.draft;
UPDATE books WHERE DOC.year < 1900 REPLACE DOC {"archived": true} EXPECT 3;
UPDATE books ID $id NOTE $$ A revised description of the same book. $$;
UPDATE books ID $id GRAPH $$ SET self:Novel REMOVE self:Book $$;
UPDATE books ID $id BINARY STREAM 'new_cover.png' COMPRESSION high;
UPDATE books ID $id REMOVE BINARY;
UPDATE books ID $id IF VERSION 3 SET DOC.checked = true;
UPDATE books ALL SET DOC.checked = true;              -- ALL is required without ID/WHERE
UPDATE books WHERE DOC.year < 1950 SET DOC.era = 'classic' MAX 100;
```

Other errors: `4QL-DOC-*` for an invalid document, `4QL-NOTE-EMPTY`, `4QL-CYPHER-*` for an invalid graph statement, `4QL-GRAPH-OWNERSHIP` for an element owned by another record, `REC-NOT-FOUND`.

## 11. DELETE

```
DELETE FROM <scope> (ID <id|$param> | WHERE <condition> | ALL) [EXPECT <n>] [MAX <n>]
```

Removes the records, their vectors, their owned graph elements, their index entries and their chunk references (FR-20). Nodes and chunks still used by another record survive; chunks that nobody uses are freed by `COMPACT`.

Without `ID`, `WHERE` or `ALL` the statement is refused with `4QL-UNSAFE-DELETE` (FR-46). `EXPECT` and `MAX` behave as in `UPDATE`.

```sql
DELETE FROM books ID $id;
DELETE FROM books WHERE DOC.year < 1900 EXPECT 2;
DELETE FROM books ALL;                                  -- empty the collection
DELETE FROM books, films WHERE DOC.archived = true EXPECT 10;
```

## 12. FETCH BINARY

```
FETCH BINARY FROM <collection> ID <id|$param> [RANGE <start>..<end>] [TO <file|$param>]
```

Streams the binary of a record to the client. With `TO` the client writes a local file; without it the bytes are returned in the response. `RANGE` is inclusive of `start` and exclusive of `end` and makes the server read only the chunks that cover it (FR-31).

Errors: `BIN-NONE` when the record has no binary, `BIN-RANGE` for an invalid range, `BIN-CORRUPT` when a chunk hash does not match, `BIN-RANGE-TRUNCATED` when the range exceeds the file.

```sql
FETCH BINARY FROM books ID $id TO 'cover.jpg';
FETCH BINARY FROM books ID $id RANGE 0..1048576 TO 'cover_part.jpg';
```

## 13. GRAPH WRITE

```
GRAPH WRITE <cypher|$$cypher$$|$param> [EXPECT <n>] [MAX <n>] [FORCE]
```

Runs a Cypher write statement outside a record insert or update, for maintenance and for links between records (FR-72). The statement creates its own anchor only when it starts with `CREATE`/`MERGE` on `self`; otherwise it edits the elements it owns.

| Element | Effect |
|---|---|
| `EXPECT n` | Declares how many elements the statement must create or change; a different count aborts the transaction with `4QL-EXPECT-MISMATCH` |
| `MAX n` | Caps the created elements (default 10 000, `4QL-GRAPH-LIMIT`) |
| `FORCE` | Lets an admin change or delete elements owned by another record; every use is written to the audit log; refused for other roles with `AUTH-FORBIDDEN` |

`GRAPH WRITE` without `EXPECT` is a dry run: it reports what would change and commits nothing. This is the `EXPECT` invariant (INV-15) applied to graph writes.

Errors: `4QL-CYPHER-SYNTAX`, `4QL-CYPHER-UNSUPPORTED`, `4QL-CYPHER-READONLY`, `4QL-GRAPH-OWNERSHIP`, `4QL-GRAPH-LIMIT`, `4QL-EXPECT-MISMATCH`, `4QL-MAX-AFFECTED`, `AUTH-FORBIDDEN`.

```sql
GRAPH WRITE $$ MATCH (a:Author {name: 'Frank Herbert'}) SET a.born = 1920 $$ EXPECT 1;
GRAPH WRITE $$ MATCH (a:Author {name: 'Frank Herbert'}) DETACH DELETE a $$ EXPECT 1 FORCE;
```

The same Cypher text appears inside `INSERT` and `UPDATE` after the `GRAPH` keyword; the difference is scope: `GRAPH` in a record statement runs inside that record's transaction, `GRAPH WRITE` runs on its own.

## 14. CYPHER

```
CYPHER <cypher|$$cypher$$|$param>
```

Read-only graph query (FR-21). Returns rows with the projected variables; supports `MATCH`, `WHERE`, `RETURN`, `ORDER BY`, `SKIP` and `LIMIT`. Variable-length paths need an upper bound (`*1..10`, default limit 10 hops, `4QL-GRAPH-HOPS`). A write clause in this statement is refused with `4QL-CYPHER-READONLY`.

```sql
CYPHER $$ MATCH (b:Book)-[:WRITTEN_BY]->(a:Author)
          RETURN a.name, count(b) ORDER BY a.name $$;
CYPHER $$ MATCH (self:Record)-[*1..3]->(n:Author) WHERE n.name = 'Frank Herbert'
          RETURN DISTINCT n.name LIMIT 10 $$;
```

The accepted subset and its error messages are listed in [docs/spec/cypher-subset.md](../spec/cypher-subset.md).
## 15. Administrator account

The community edition has one account, `admin`.

| Statement | Role |
|---|---|
| `ALTER USER admin SET PASSWORD <$param|'literal'>` | admin |

The password is stored as an Argon2 hash and is never written to a log. A weak password is refused (`4QL-PASSWORD-WEAK`); a literal secret in the statement is accepted with the warning `AUTH-LITERAL-SECRET`, so always pass `$param`.

```sql
ALTER USER admin SET PASSWORD $new_pw;
```

## 16. Tokens

| Statement | Role |
|---|---|
| `CREATE TOKEN FOR user [EXPIRES 'rfc3339']` | admin |
| `REVOKE TOKEN <id|$param>` | admin |
| `SHOW TOKENS [FOR user]` | admin |

The token secret is shown exactly once, in the response of `CREATE TOKEN`; only its hash is stored. Without `EXPIRES` the token does not expire. `SHOW TOKENS` lists `id`, `user`, `expires` and `created`, never the secret. Unknown token: `AUTH-TOKEN-NOT-FOUND`.

```sql
CREATE TOKEN FOR admin EXPIRES '2027-01-01T00:00:00Z';
SHOW TOKENS FOR admin;
REVOKE TOKEN '018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27';
```

The secret of `CREATE TOKEN` is the only value in 4alldb that is displayed once and cannot be read again. Copy it when the statement runs.

## 17. Session settings

| Statement | Role |
|---|---|
| `SET VERBOSITY quiet\|brief\|full\|debug` | read |
| `SET LANGUAGE 'tag'` | read |
| `SET FORMAT text\|json` | read |

`SET` changes the session only; a new connection starts with the server default (`brief`, the language of `HELLO`, `FORMAT` from the client). A per-statement `VERBOSITY`, `LANGUAGE` or `FORMAT` wins over the session value.

```sql
SET VERBOSITY quiet;
SET LANGUAGE 'pt-BR';
SET FORMAT json;
```

The language of a session is chosen in this order (FR-60): the statement or session `LANGUAGE`, the language of `HELLO` (the CLI sends `--lang`, or `en-US`; it ignores `LANG`), the server default, and finally `en-US`. Tags are case-insensitive.

## 18. Administration

| Statement | Role |
|---|---|
| `STATS` | read |
| `REINDEX [collection]` | admin |
| `COMPACT` | admin |
| `BACKUP TO 'directory'` | admin |
| `HELP [statement]` | read |
| `EXPLAIN <statement>` | role of the inner statement |

### STATS

Returns one row per counter (`counter`, `value`):

| Counter | Meaning |
|---|---|
| `collections` | collections stored |
| `records` | records stored |
| `vectors` | passages and vectors stored |
| `nodes`, `relationships` | graph elements |
| `free_nodes`, `free_relationships` | graph elements owned by nobody (available for sharing) |
| `orphan_chunks`, `orphan_bytes` | chunks no record references and the stored bytes `COMPACT` frees |
| `chunks`, `chunk_refs` | chunks stored and references to them |
| `binaries`, `uploads` | binaries and unfinished uploads |
| `users` | users |
| `bytes_logical` | sum of the binary sizes as uploaded |
| `bytes_stored` | space actually used by the referenced chunks |
| `queries`, `slow_queries` | queries served and queries above the slow-query threshold |
| `uptime_seconds` | seconds since the server started |
| `db_file_bytes`, `rss_bytes`, `flushes` | size of `db.redb`; resident memory (Linux, else 0); durability flushes (group commit, ADR-0018) |

The response also carries `model` (`name`, `version`, `dims`) and `format_version`.

### REINDEX

Regenerates the vectors of the notes of one collection, or of every collection when the collection is omitted, with the current model (FR-15). Vectors of an older model version are never compared with query vectors; a search over a collection that still holds only old vectors returns the warning `VEC-STALE-MODEL`. `REINDEX` keeps serving reads while it runs.

### COMPACT

Frees the chunks that no record references and the entries left by deleted records (FR-32). It is safe to run while the server is in use; it takes a while on a large data directory.

### BACKUP

`BACKUP TO` writes a consistent copy of the data directory to the given path while the server keeps running. The path must be a writable directory (`ADM-BACKUP-TARGET`). Restoring is offline: stop the server, run `4alldbd restore --from BACKUP --data-dir DIR` (it checks every file's BLAKE3 and then the restored database against the counts in `MANIFEST.json`: collections, records, vectors, nodes, relationships and chunks; a mismatch is `ADM-RESTORE-MISMATCH`). Formats newer than the binary are refused (`SRV-FORMAT-NEWER`).

### SHOW SLOW

`SHOW SLOW` (admin) lists the last 100 statements slower than `slow_query_ms`: time, `elapsed_ms`, statement with passwords hidden, newest first. `STATS` keeps counting them. The server journal also replaces every value with `?` unless `slow_query_literals` is true.

### HELP

`HELP` lists every topic with its syntax; `HELP <statement>` shows the syntax, an example and the message of one statement. An unknown topic is answered with the closest names (`4QL-HELP-UNKNOWN`).

```sql
STATS;
REINDEX books;
COMPACT;
BACKUP TO '/var/backups/4alldb/2026-12-09';
HELP FIND;
HELP GRAPH WRITE;
```

## 18b. EXPORT and IMPORT

`EXPORT [scope] [WHERE condition] TO 'dir'` (admin) writes a bundle: `manifest.json` with a BLAKE3 per file, collections with indexes and compression, records (document, note, owned graph, binary reference), free and shared graph, the original binaries and a README. `IMPORT FROM 'dir' [RENAME COLLECTION a TO b]... [DRY RUN]` (admin) re-inserts it. IDs are generated again; the old one is kept in `META.origin.id` and `id_map-default.jsonl` lists old → new. With a scope or `WHERE`, only the chosen records are exported; links from them to records left out are dropped and counted (`links_dropped`, warning `EXP-LINKS-DROPPED`), so the bundle imports cleanly. Running IMPORT again adds nothing. Offline: `4alldbd export|import --data-dir DIR --to|--from BUNDLE`.

## 19. Conditions

A condition combines four sources (the document, the note, the graph and the record identity) with `NOT`, `AND`, `OR` and parentheses. Precedence: `NOT` binds tighter than `AND`, which binds tighter than `OR`.

| Form | Meaning |
|---|---|
| `DOC.path <op> value` | Comparison: `=`, `!=`, `<>`, `<`, `<=`, `>`, `>=`. `<op>` with equal values is the identity; a comparison between different types is false, not an error |
| `META.x <op> value` | Same as `DOC._x` (FR-75); a dotted path continues after the first segment: `META.binary.size` ≡ `DOC._binary.size`. Also valid in `RETURN` and `ORDER BY` (the column is named `DOC._x`) |
| `DOC.path IN [v1, v2, ...]` | Value equals one of the list |
| `DOC.path CONTAINS v` | The array at `path` holds `v`, or the string at `path` contains `v` as a substring |
| `DOC.path EXISTS` | The path is present; `NOT DOC.path EXISTS` is the negative |
| `NOTE NEAR text [USING mode] [MIN SCORE x] [TOP k]` | Note search; the record matches when its score is at least `MIN SCORE` (default 0). `TOP k` keeps the k best of the records that pass the conditions joined by `AND` (default 100). `mode`: `HYBRID` (default) ranks by `vector + 2 × lexical²` (the score is that sum up to 0.5 and `1 - 0.25 / sum` above it, so without shared words it equals `VECTOR`); `VECTOR` = cosine of the best passage (the behaviour before ADR-0024); `LEXICAL` = BM25 of the best passage divided by the query's upper bound (0 to 1), returning only records that share a word (use it for names and identifiers: `VECTOR` scores names that do not exist, and a query in one language scores much lower against notes in another, so keep `MIN SCORE` low). Words are split at camelCase and `_`, accents are ignored and en/pt stopwords never score |
| `GRAPH MATCH pattern` | The record's node `self` matches the pattern; other records' nodes may be traversed |
| `ID = 'id'` | The record has this ID |

Paths cross arrays: `author.name = 'x'` matches when any element of the `author` array has that `name`. A missing path makes the condition false except for `EXISTS` and comparisons with `null`.

Notes:

- `SCORE` and `NOTE NEAR` are read-only concepts; they are refused in `UPDATE` and `DELETE` conditions where they cannot be applied (`4QL-VALUE`).
- A pattern in `GRAPH MATCH` must be a node pattern or a path and is limited to 10 hops.
- `NOTE NEAR` embeds the query text once. On a multi-collection scope the collections are searched in parallel (section 21).

```sql
FIND IN books WHERE DOC.year >= 1960 AND DOC.year < 1970;
FIND IN books WHERE DOC.tags IN ['science fiction', 'space opera'];
FIND IN books WHERE DOC.title CONTAINS 'Dune';
FIND IN books WHERE DOC.isbn EXISTS AND NOT DOC.draft EXISTS;
FIND IN books WHERE NOTE NEAR 'desert planet politics' MIN SCORE 0.35 TOP 200;
FIND IN books WHERE GRAPH MATCH (self)-[:WRITTEN_BY]->(:Author {name: 'Frank Herbert'});
FIND IN books WHERE ID = '018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27';
```

## 20. RETURN, ORDER BY, SKIP, LIMIT

| Projection | Content |
|---|---|
| `DOC` | the whole document, reserved keys included |
| `DOC.path` | one document value; a path that does not exist yields `null` |
| `META.path` | the same as `DOC._path`, for the automatic metadata |
| `BINARY` | the automatic metadata object |
| `BINARY.field` | one field of that metadata (`name`, `size`, `media_type`, `hash`, ...) |
| `NOTE` | the note text (a string) |
| `NOTE.passages` | the passages the vectors come from: `position`, `source` (`user`/`auto`), `language`, `text`, `model`, `model_version` |
| `GRAPH` | the graph elements owned by the record |
| `SCORE` | note score of the chosen `NOTE NEAR` mode, `null` without `NOTE NEAR` |
| `ID` | the record ID |
| `COLLECTION` | the collection of the row; present in multi-scope results |
| `OWNER` | the owner of the row (`FIND` kinds) |

`RETURN` selects the columns at every verbosity level: with `RETURN`, each row carries only the requested projections (`quiet` suppresses the summary; `brief` renders a table; `full`/`debug` render expanded record blocks without truncating long values, and `debug` still adds the plan). Only when `RETURN` is omitted do `full` and `debug` return every part (`id`, `doc`, `note`, `graph`, `binary`, `score`); `quiet` then returns the count and record IDs. The shell command `\x` sends `full` with each statement: with `RETURN` it shows the requested fields expanded; without `RETURN` it returns whole records.

`ORDER BY` accepts a document path, `META.path`, `BINARY.field`, `SCORE`, `ID` and `COLLECTION`, each optionally followed by `ASC` (default) or `DESC`. Values of different types are ordered by type; `null` sorts last. `SKIP` and `LIMIT` take a non-negative integer or a parameter.

```sql
FIND IN books WHERE NOTE NEAR 'desert' RETURN ORDER BY SCORE DESC LIMIT 10;
FIND IN books RETURN DOC.title, BINARY.name, SCORE ORDER BY DOC.year DESC, ID;
FIND IN books RETURN SCORE ORDER BY SCORE DESC SKIP 20 LIMIT 20;
```

`SKIP` without `ORDER BY` over an unordered scan is stable only for a single collection and a single query; pass `ORDER BY ID` when the order matters across requests.

## 21. Scopes and mass writes

`FIND`, `UPDATE` and `DELETE` accept a scope instead of one collection name (FR-66..FR-70):

| Scope | Meaning |
|---|---|
| `books` | one collection |
| `books, films` | the listed collections |
| `'liv*'` or `$pattern` | quoted pattern; `*` is the only wildcard and matches any suffix |
| `*` | every collection |

| Rule | Detail |
|---|---|
| Extra column | Multi-scope rows carry `collection`; `SCORE` stays comparable across collections (ties break by UUIDv7) |
| Unknown name | A name with no match returns zero rows, not an error |
| Privilege | `FIND` over any scope needs only `read`. `UPDATE`/`DELETE` over a multi-scope, `*` or a pattern need the `admin` role (`AUTH-FORBIDDEN` otherwise) |
| `WHERE` | Mandatory on mass writes |
| `EXPECT n` | Without it the statement is a dry run: the response reports the counts that would change (`extra.dry_run` in JSON) and nothing is written. With it the count is verified inside the write lock and a mismatch aborts everything (`4QL-EXPECT-MISMATCH`) |
| `MAX n` | Caps the affected rows (server setting `max_affected`, default 1 000; `4QL-MAX-AFFECTED`) |
| Atomicity | One transaction for the whole statement |
| Refused actions | `BINARY STREAM` (`4QL-SCOPE-STREAM`) and writes to `_` keys (`4QL-DOC-RESERVED-KEY`) |
| Vector search | `NOTE NEAR` over `*` embeds the query once and searches each collection in parallel; collections with only old-model vectors are skipped with a `VEC-STALE-MODEL` warning |
| Audit | Mass statements and `FORCE` writes are written to the `tracing` target `audit` with user, role, kind, dry-run and affected count, never the values |

```sql
FIND IN * WHERE NOTE NEAR 'desert planet' MIN SCORE 0.3 RETURN DOC.title, COLLECTION, SCORE LIMIT 20;
FIND IN 'liv*' WHERE DOC.year > 2000 RETURN DOC.title, COLLECTION;

UPDATE * WHERE DOC.archived = true SET DOC.hidden = true;              -- dry run, nothing written
UPDATE * WHERE DOC.archived = true SET DOC.hidden = true EXPECT 12;    -- commits exactly 12
DELETE FROM books, films WHERE DOC.year < 1900 EXPECT 5;
```

Single-collection statements keep the previous behaviour: `EXPECT` is optional, `MAX` still caps the rows and a whole-collection change still needs `ALL`.
## 22. Binary storage

A binary streams from the client to the server; neither side loads the whole file into memory (FR-24).

| Property | Value |
|---|---|
| Chunking | FastCDC, content defined: 1 MiB minimum, 4 MiB average, 16 MiB maximum (FR-25) |
| Hash | BLAKE3 per chunk and for the whole file; verified on every read (FR-26) |
| Deduplication | One copy per chunk hash, with a reference count (FR-27) |
| Compression | zstd level 3/9/19/22 or none; a chunk that shrinks less than 3 % is stored raw (FR-28, FR-29) |
| Parallelism | Chunks are compressed and decompressed on several cores, order preserved (FR-30) |
| Ranges | `FETCH BINARY ... RANGE` reads only the covering chunks (FR-31) |
| Resume | Not in v1: an interrupted upload stores nothing and must be retried (FR-32 is a "should"; ADR-0011) |
| Packs | Append-only pack files of about 1 GiB; `COMPACT` frees unreferenced chunks |

Compression levels: `none`, `fast`, `balanced` (default), `high`, `ultra`. The level may be set per collection (`CREATE`/`ALTER COLLECTION`), per insert or per binary replacement (`COMPRESSION`); the statement value wins.

### Automatic metadata in D

`_binary` holds:

| Key | Content |
|---|---|
| `name` | original file name, when the client sent one |
| `size` | size in bytes |
| `hash` | BLAKE3 of the whole file |
| `media_type` | from the magic bytes first, from the extension second |
| `stored_size`, `compression`, `ratio` | how the file was stored |
| `chunks` | number of chunks |
| `uploaded` | upload time in UTC (RFC 3339) |
| `warnings` | extractor problems, when any |

Per format, when an extractor recognises the file: images add `width`, `height`, `camera_model`, `camera_make`, `date_taken`; PDF adds `pages`, `title`, `author`; audio adds `duration_seconds`, `title`, `artist`, `album`; ZIP and TAR add `entries` and `entry_count` (FR-36).

Extractors run with a time and a memory limit and read only the header or a bounded part of the file. A failing extractor never fails the insert: the generic metadata is stored and the problem goes to `_binary.warnings` (FR-38).

### Automatic metadata in V

One sentence per supported language is stored as a passage with source `auto` (FR-37, FR-64). Example, en-US: "JPEG image named dune_cover.jpg, 1200 by 1800 pixels, 384 KB, taken on 2021-03-04." pt-BR: "Imagem JPEG chamada dune_cover.jpg, 1200 por 1800 pixels, 384 KB, tirada em 2021-03-04." A search in either language finds the record; the automatic sentences are replaced when the binary is replaced or removed (FR-40).

### Automatic metadata in G

```cypher
(self)-[:HAS_BINARY]->(:Binary {hash, size, media_type, name})
(:Binary)-[:OF_TYPE]->(:MediaType {name})
```

`Binary` merges by `hash`, `MediaType` by `name`, so two records with the same file point to the same `Binary` node.

## 23. Authentication

The community edition has one account, `admin`, which may run every statement. It signs in with its password or with a token. A missing or invalid credential returns `AUTH-REQUIRED` or `AUTH-FAILED`.

Statements about other databases, users and roles are part of the enterprise edition and answer `4QL-EDITION` here.

## 24. Output, verbosity and language

| Level | Content |
|---|---|
| `quiet` | count and record IDs; with `RETURN`, only the requested fields (no summary) |
| `brief` (default) | the requested fields plus a one-line summary |
| `full` | with `RETURN`, the requested fields expanded without truncation; without it, document, note passages, owned graph data, binary metadata |
| `debug` | `full` plus the plan, the time of each step, the scores and the indexes used |

Every response carries, at every level:

| Field | Content |
|---|---|
| `status` | `ok`, `partial`, `failed` or `blocked` |
| `counts` | counters relevant to the statement (`found`, `created`, `updated`, `deleted`, `affected`) |
| `elapsed_ms` | time of the statement |
| `warnings` | problems that did not abort the statement |
| `summary` | one line in plain words, from `brief` up |
| `rows` | the result rows |
| `extra` | level and statement specific data (plan, `dry_run`, `model`, ...) |

Text and JSON carry the same content (FR-50). Text output follows the language for numbers and dates: `1,234.5` in en-US, `1.234,5` in pt-BR. Integers with fewer than five digits are not grouped (a year reads `1984`, never `1.984`); decimals and larger integers are. JSON always uses neutral forms: JSON numbers (dot as decimal separator) and RFC 3339 timestamps in UTC (FR-62).

Never translated (FR-61): 4QL keywords, error codes, JSON field names, reserved document keys, graph labels and relationship types created by 4alldb (`Record`, `Binary`, `MediaType`, `Entity`, `Domain`, `Language`, `Concept`, `HAS_BINARY`, `OF_TYPE`, `REFERS_TO`, `LINKS_TO`, `IN_LANGUAGE`, `MENTIONS`, `IS_A`, `RELATED_TO`, `ALIAS_OF`, `HAS_<FIELD>`).

A message missing in the selected catalog falls back to en-US and logs a warning; it never fails the statement (FR-63).

## 25. Error codes

Every error carries `code`, `message`, `line`, `column`, `fragment` and `hint` (FR-52). The code is stable and never translated; the message and the hint follow the response language.

### Statement and record errors (`4QL-*`)

| Code | Meaning |
|---|---|
| `4QL-SYNTAX-001` | unexpected token inside the statement or after its end |
| `4QL-SYNTAX-002` | unterminated `'...'`, `"..."` or `$$ ... $$`; the shell keeps reading input instead of failing |
| `4QL-SYNTAX-003` | invalid number |
| `4QL-SYNTAX-004` | empty text, unknown keyword, or a statement not accepted in this context |
| `4QL-SYNTAX-005` | more than one statement in the same request |
| `4QL-COLL-EXISTS`, `4QL-COLL-NOT-FOUND`, `4QL-COLL-NAME` | collection already exists, does not exist, invalid name |
| `4QL-COMPRESSION` | unknown compression level |
| `4QL-INDEX-EXISTS`, `4QL-INDEX-NOT-FOUND`, `4QL-INDEX-UNIQUE` | index already exists, does not exist, duplicate value in a unique index |
| `4QL-DOC-NOT-OBJECT` | the document is not a JSON object |
| `4QL-DOC-JSON` | invalid JSON |
| `4QL-DOC-RESERVED-KEY` | user document wrote a reserved `_` key |
| `4QL-DOC-TOO-LARGE`, `4QL-DOC-LIMIT` | document above the size limit, or above the depth/field limit |
| `4QL-NOTE-EMPTY` | empty note |
| `4QL-ID-INVALID` | malformed record ID |
| `4QL-RECORD-MISSING-PART` | a mandatory part of the record is missing |
| `4QL-PARAM-MISSING` | a `$param` used by the statement was not supplied |
| `4QL-VALUE` | a value has the wrong shape (negative limit, wrong type, unapplicable condition) |
| `4QL-PATH` | invalid document path (empty component, reserved path for an index) |
| `4QL-VERBOSITY`, `4QL-FORMAT` | unknown verbosity level or output format |
| `4QL-EXPLAIN-UNSUPPORTED` | the statement cannot be explained |
| `4QL-HELP-UNKNOWN` | unknown help topic |
| `4QL-PASSWORD-WEAK` | password below the minimum strength |
| `4QL-CYPHER-SYNTAX`, `4QL-CYPHER-UNSUPPORTED`, `4QL-CYPHER-READONLY`, `4QL-CYPHER-NO-SELF` | graph text invalid, outside the subset, a write inside `CYPHER`, or no reference to `self` |
| `4QL-GRAPH-LIMIT`, `4QL-GRAPH-HOPS`, `4QL-GRAPH-OWNERSHIP` | too many elements created, path above the hop limit, element owned by another record |
| `4QL-KIND-COND`, `4QL-KIND-PROJ` | condition or projection not available on a `FIND <kind>` table |
| `4QL-UNSAFE-UPDATE`, `4QL-UNSAFE-DELETE` | update or delete without `ID`, `WHERE` or `ALL` |
| `4QL-EXPECT-MISMATCH`, `4QL-MAX-AFFECTED` | affected count differs from `EXPECT`, or `MAX` was reached |
| `4QL-SCOPE-STREAM` | `BINARY STREAM` inside a mass write |
| `4QL-JOIN-SCOPE`, `4QL-JOIN-LIMIT` | a JOIN over several collections or databases; more than 4 joins |
| `4QL-JOIN-ALIAS-RESERVED`, `4QL-JOIN-ALIAS-DUP` | an alias that is a reserved word, or used twice |
| `4QL-JOIN-ON`, `4QL-JOIN-ON-REQUIRED`, `4QL-JOIN-AMBIGUOUS` | an `ON` that does not compare this join with an earlier alias; no `ON` and no declared relation; several declared relations |
| `4QL-JOIN-WHERE`, `4QL-JOIN-ORDER` | a condition mixing aliases; `ORDER BY` a joined alias |
| `4QL-JOIN-APPROX-WRITE` | `FUZZY`/`NEAR` in an `UPDATE`/`DELETE` |
| `4QL-JOIN-NORMALIZED`, `4QL-JOIN-STRICT`, `4QL-JOIN-STRICT-MISS` (warnings) | a match relied on normalization; `FUZZY`/`NEAR` ignored on masked fields; masked fields left out what normalization would match |

`EXP-TARGET`, `IMP-MANIFEST`, `IMP-FORMAT`, `IMP-CHECKSUM`, `IMP-GRAPH` (EXPORT/IMPORT).

### Other prefixes

| Prefix | Source |
|---|---|
| `REC-*` | record state: `REC-NOT-FOUND`, `REC-VERSION-CONFLICT` |
| `BIN-*` | binary: `BIN-NONE`, `BIN-RANGE`, `BIN-RANGE-TRUNCATED`, `BIN-CORRUPT`, `BIN-EXTRACT`, `BIN-EXTRACT-TIMEOUT`, `BIN-EXTRACT-TRUNCATED`, `BIN-UPLOAD-NOT-FOUND`, `BIN-UPLOAD-CANCELLED` |
| `AUTH-*` | authentication and authorization: `AUTH-REQUIRED`, `AUTH-FAILED`, `AUTH-FORBIDDEN`, `AUTH-TOKEN-NOT-FOUND`, `AUTH-LITERAL-SECRET` |
| `ADM-*` | administration: `ADM-BACKUP-TARGET` |
| `GRF-*` | graph write protection: `GRF-FORBIDDEN` |
| `4QL-GRAPH-REQUIRED` | the `GRAPH` text ended with `REQUIRE MATCH` and a `MATCH` in it found nothing; nothing was stored (`INSERT`) or changed (`UPDATE ... GRAPH`) |
| `4QL-HINT-INDEX` (warning) | a `FIND` on a collection with 1 000 or more records filtered by a field without an index and scanned them all; `CREATE INDEX ON collection (path)` would help |
| `4QL-GRAPH-GENERATED` (warning) | an `INSERT` record had no `GRAPH` part, so the generated graph was stored (`count` = records). Add a `GRAPH` to say more |
| `DRV-DISABLED`, `DRV-SAMPLE-SMALL` (warning), `DRV-SAMPLED` (warning) | the derived layer is off; too few records to activate a rule; the pass read only the first records (section 30) |
| `EVD-DISABLED`, `EVD-NOT-FOUND`, `EVD-NOT-ENROLLED`, `EVD-TOMBSTONED`, `EVD-NOT-TOMBSTONED`, `EVD-SCOPE`, `EVD-PROOF-TOO-LARGE`, `EVD-KEY-IO`, `EVD-TREE-CORRUPT`, `EVD-HASH-MISMATCH` | evidence is off, the record is missing, has no leaf, was deleted or is not deleted, the `PROVE FIND` scope or size is not allowed, the key file cannot be used, the log or a record disagrees with its leaf (section 29) |
| `4QL-GRAPH-NO-MATCH` (warning) | a `MATCH` in the `GRAPH` of an `INSERT` or `UPDATE` found nothing, so the relationships that depend on it were not created; the record is still stored. Check labels and properties of the target nodes (`count` = records affected) |
| `4QL-NOTE-TOO-LARGE` | the note is larger than the limit in **bytes** (accented letters use 2 or more); `limit` and `size` are in the message |
| `VEC-*` | vectors: `VEC-STALE-MODEL` (warning) |
| `SRV-*` | server: `SRV-CONFIG`, `SRV-PORT-IN-USE`, `SRV-TLS-REQUIRED`, `SRV-STATEMENT-LIMIT`, `SRV-RESULT-LIMIT`, `SRV-TIMEOUT`, `SRV-CANCELLED`, `SRV-CONN-LIMIT`, `SRV-DISK-FULL`, `SRV-STORAGE`, `SRV-FORMAT-NEWER`, `SRV-FORMAT-OLDER`, `SRV-SHUTDOWN` |
| `PROTO-*` | protocol: `PROTO-FRAME`, `PROTO-VERSION` |
| `GRAPH-*` | graph maintenance: `GRAPH-ORPHAN-KEPT` (warning), `GRF-DANGLING` (warning: other records' edges to a deleted record were removed) |
| `I18N-*` | message catalog: `I18N-FALLBACK` is a warning that a message is missing in the selected language (the en-US text is used) or that an unknown `LANGUAGE` tag kept the session default |

Example error, `FORMAT json`:

```json
{"status":"failed","error":{"code":"4QL-CYPHER-NO-SELF",
 "message":"The graph statement does not reference self.",
 "line":3,"column":9,"fragment":"MERGE (a:Author {name: 'Frank Herbert'})",
 "hint":"Add self, for example: SET self:Book"}}
```

## 26. Limits and defaults

Server settings come from a TOML file, environment variables (`FOURALLDB_` + upper case) and command-line flags; priority is flag > environment > file > default.

| Setting | Default | Effect |
|---|---|---|
| `bind` | `127.0.0.1` | listening address; remote clients require TLS |
| `port` | `16180` | TCP port |
| `data_dir` | `/var/lib/4alldb` | key-value file, pack files, index files |
| `default_compression` | `balanced` | level of a collection that does not set one |
| `max_document_size` | 16 MiB | largest document accepted |
| `log_level`, `log_format` | `info`, `text` | structured logs (`json` for collection) |
| `default_language` | `en-US` | language when the client sends none |
| `tls_cert`, `tls_key` | none | rustls certificate and key |
| `max_connections` | 64 | simultaneous connections |
| `query_timeout_secs` | 30 | per-statement timeout |
| `slow_query_ms` | 1000 | threshold of the slow-query log |
| `max_statement_bytes` | 1 MiB | largest statement text |
| `max_result_rows` | 100 000 | rows buffered per response |
| `max_affected` | 1 000 | default `MAX` of a mass write |
| `shutdown_grace_secs` | 10 | time allowed to finish open statements on SIGTERM |
| `workers` | 0 (auto) | CPU threads for embedding, compression, hashing and HNSW |
| `db_cache_mib` | 128 | page cache of the database file (the library default would be 1 GiB) |

Fixed limits, not configurable per statement: document depth 64, 10 000 fields per document, note 1 MiB, 10 000 graph elements created per statement, 10 hops per variable-length path, 8 MiB per protocol frame, passages of about 200 words with 20-word overlap, HNSW index from 20 000 vectors per collection.

## 27. Client commands

### Flags

| Flag | Meaning |
|---|---|
| `-c <statement>` | run one statement and exit |
| `--file`, `-f <file>` | run every statement of a file; a relative `BINARY STREAM` path not found from the current directory is looked for next to the file |
| `--param`, `-p name=json` | bind `$name`; repeatable |
| `--host`, `--port` | server address (default `127.0.0.1:16180`) |
| `--user`, `--token` | credentials |
| `--tls`, `--ca <file>` | enable TLS, certificate authority to verify |
| `--lang <tag>` | message language (`en-US`, `pt-BR`) |
| `--json` | JSON output (default in the library, optional in the client) |
| `--quiet`, `-q` | suppress progress output (`ingest`) |
| `--force` | allow a local file to be overwritten by `FETCH BINARY ... TO` |
| `--help`, `-h`; `--version`, `-V` | usage; version and edition (`Community` or `Enterprise`, from the server handshake; `Community` offline) |

Environment: `FOURALLDB_HOST`, `FOURALLDB_PORT`, `FOURALLDB_USER`, `FOURALLDB_TOKEN`, `FOURALLDB_PASSWORD`, `FOURALLDB_DATABASE`. A flag wins over the environment. `--database NAME` (or `FOURALLDB_DATABASE`) selects the database on enterprise servers; `4alldb help ingest` shows the ingest options.

### Ingest and search

`4alldb ingest <folder> --collection NAME [--database DB] [--clean boilerplate|none] [--dedup report|skip|off] [--dry-run] [--ocr] [--no-binary] [--strict] [--repair] [--legacy] [--quiet]` loads PDF, TXT and MD files as one record per page (markdown/TXT split into numbered segments) and any other file as one record; hidden entries and symbolic links are skipped. Each record has `DOC.source.{name,path,hash,raw_hash}`, `DOC.page`, `DOC.pages`, `DOC.records` and `DOC.ingest.*` (pipeline version, extractor, mode, quality, text hash; the first record also carries `doc_hash`, page coverage and boilerplate count), the cleaned page text as note, a `PAGE_OF` edge to a `Document` node, and the original file is attached as a binary on the first record (unless `--no-binary`). Text is canonicalized and boilerplate/page numbers/watermarks are removed by default (`--clean=none` disables it; `--strict` refuses a file with a possible personal watermark). Exact duplicate documents/pages are reported by default (`--dedup=report`), skipped with an alias in `DOC.source.aliases` under `--dedup=skip`, or ignored under `--dedup=off`/`--legacy`. Content already stored is skipped; an interrupted file is loaded again; textless PDFs are retried with `--ocr`/`--repair`; new content at the same path replaces the old. Progress is shown on stderr by default; `--quiet` silences it. `4alldb help ingest` lists the options.

`4alldb search NAME "query" [--mode hybrid|lexical|vector] [--limit N]` prints `file:page`, the score and the text around the first word found. Use `lexical` for exact wording and names.

### Shell

The shell reads multi-line input until `;` and treats an empty line on a complete statement as "run it". It keeps history (`$XDG_STATE_HOME/4alldb/history`) and, on a terminal, offers:

| Feature | Behaviour |
|---|---|
| Completion (Tab) | after `IN`, `FROM`, `INTO`, `\d` and `\c`: collection names; after `\`: shell commands; elsewhere: 4QL keywords |
| Highlighting and hints | keywords, `'text'`, `$$ Cypher $$` and meta-commands are coloured as you type; the history suggests the rest of a line (grey) |
| Colour | bold table headers, dim `∅` (null), cyan record IDs, red errors; off when output is not a terminal or `NO_COLOR` is set |
| Width | tables fit the terminal width (display width: CJK and emoji align); `∅` is null, `⏎` a line break inside a cell, `…` a cut value |
| Pager | output taller than the screen goes through `$PAGER` (default `less -FRX`) |
| Prompt | `4alldb=# ` (admin) / `4alldb=> `; `-` instead of `=` on continuation lines; `4alldb(books)=# ` with a current collection (`\c`) |

| Command | Effect |
|---|---|
| `\q`, `exit`, `quit` | leave the shell |
| `\?`, `help` | list the shell commands |
| `\l` | list collections |
| `\d` | list collections; `\d name` describes a collection |
| `\x` | toggle expanded output (sends `VERBOSITY full`; with `RETURN`, only the requested fields expanded; without `RETURN`, whole records) |
| `\json`, `\text` | change the output format |
| `\lang <tag>` | change the message language |
| `\i <file>` | run the statements of a file |
| `\c [name]` | set the current collection (shown in the prompt; a bare `\d` describes it); `\c` alone clears it |
| `\timing` | show or hide the elapsed time of each response |
| `\pager` | turn the pager on or off |
| `\conninfo` | server, port, user, TLS state |
| `\v`, `\version` | server version and edition |

Ctrl-C clears the statement being typed and keeps the session open. While a statement runs, Ctrl-C **cancels** it (also in `-c` and `--file` mode): a running `FIND` or `CYPHER` is answered at once with `SRV-CANCELLED` and the connection stays usable; any other statement is asked to stop at its next check and answers with its real outcome (it may already have committed). A second Ctrl-C leaves the client immediately.

In text mode the shell leaves one blank line after the output of every command, and `-c`/`--file` scripts put one between statements (none after the last). `--json` output stays one object per line with no blank lines.

```bash
4alldb -c "FIND COLLECTIONS" --json
4alldb -c "INSERT INTO books DOC \$doc NOTE \$note GRAPH \$graph" -p doc='{"title":"Dune"}' -p note='Politics on a desert planet.' -p graph='SET self:Book'
4alldb -c "FETCH BINARY FROM books ID \$id TO 'cover.jpg'" -p id='018f3c2e-7a41-7c3b-9d52-4e8a1b6f0c27'
4alldb --host db.example --port 16180 --tls --ca ca.pem --lang pt-BR
```

## 29. Evidence

Every record write adds one leaf to an append-only Merkle log kept in the same transaction as the write (ADR-0034, FR-113). A checkpoint signs the root with ML-DSA-65 (FIPS 204, post-quantum; FR-114). A bundle carries the leaf, its audit path and a checkpoint, and `4alldb verify` checks it offline with a public key the reader already trusts. With `evidence = "off"` nothing is recorded and `PROVE` answers `EVD-DISABLED`.

```
EVIDENCE STATUS
EVIDENCE CHECKPOINT
EVIDENCE CHECK [collection]
PROVE RECORD FROM <collection> ID <id|$param> [WITH PAYLOAD]
PROVE ABSENCE RECORD FROM <collection> ID <id|$param>
PROVE FIND IN <collection> [WHERE ...] [ORDER BY ...] [SKIP n] [LIMIT n] [WITH PAYLOAD]
```

| Statement | Role | Result |
|---|---|---|
| `EVIDENCE STATUS` | read | Counters `tree_size`, `leaves`, `checkpoints`, `tombstones`; `extra.evidence` has `key_id`, `public_key` (base64), `root` and the latest checkpoint |
| `EVIDENCE CHECKPOINT` | admin | Signs the current root (a checkpoint already at this size is reused); `extra.evidence.checkpoint` |
| `EVIDENCE CHECK` | admin | Recomputes every record hash and the whole tree; `checked` and `divergences` counters, one row per divergence. Changes nothing |
| `PROVE RECORD` | read | `extra.evidence` is the bundle. Scope `hash` proves the record existed with that hash; `WITH PAYLOAD` adds the content (document, note, graph, binary metadata) so the verifier recomputes the hash |
| `PROVE ABSENCE RECORD` | read | Bundle of kind `absence`, scope `tombstone`: the record existed and was deleted |
| `PROVE FIND` | read | The rows of the `FIND` plus one bundle with an inclusion proof for each row (at most 100). It proves the rows existed, **not** that the ranking is right or that no better row exists |

What a record commits to: its collection, ID, `_version`, `_created`, `_updated`, the user document (RFC 8785 canonical JSON), the note (Unicode NFC), the owned graph (the user's and the generated one, ADR-0041) and the binary hash and metadata. The vectors and the derived layer are not part of it, so `REINDEX` and the derived queue never add a leaf. Every update adds a leaf (the version and `_updated` change); a delete adds a tombstone.

What a bundle does **not** say: that the content is true, that the log holds every record, or anything about a record written while evidence was off. Its `level` is `L1` and its `scope` names what was proved.

```sql
PROVE RECORD FROM books ID '018f...' WITH PAYLOAD;
```
```sh
4alldb --json -c "EVIDENCE STATUS"                                   # keep extra.evidence.public_key
4alldb --json -c "PROVE RECORD FROM books ID '018f...'" > reply.json  # take extra.evidence into bundle.json
4alldb verify bundle.json --key public_key.txt                       # offline; exit 0 verified, 1 refused, 2 usage
```

Errors: `EVD-DISABLED`, `EVD-NOT-FOUND`, `EVD-NOT-ENROLLED`, `EVD-TOMBSTONED`, `EVD-NOT-TOMBSTONED`, `EVD-SCOPE`, `EVD-PROOF-TOO-LARGE`, `EVD-KEY-IO`, `EVD-TREE-CORRUPT`, `EVD-HASH-MISMATCH`.

## 30. Discovery

The engine reads what a collection says about itself and reports it (ADR-0040, ADR-0043). It is statistics only: no model, no network, nothing written to a record, to the user's graph or to the evidence log. `derive = off` turns it off (`DRV-DISABLED`).

```
DISCOVER [ON <collection>] [KIND <kind>] [TOP <n>]
RELATED TO <collection> ID <id|$param> [TOP <n>]
CYPHER <text> [WITH DERIVED [FRESH]]
FIND IN <collection> WHERE GRAPH MATCH <pattern> [WITH DERIVED [FRESH]]
SHOW GRAPH RULES [ON <collection>]
DERIVE STATUS
DERIVE REBUILD [<collection>]
PIN GRAPH RULE <path> ON <collection>
DROP GRAPH RULE <path> ON <collection>
REGENERATE GRAPH [ON <collection>]
MARK SECRET <collection> (<path>)
UNMARK SECRET <collection> (<path>)
SHOW SECRETS [ON <collection>]
```

| `kind` | What it says |
|---|---|
| `entity` | a short-text field whose values repeat across records: each value can link records (a node). `state` is `active` or `candidate` |
| `property` | few distinct values and one covers over 20% of the records: an attribute to filter on, not a node |
| `identifier` | nearly every value is unique: index it |
| `date` | the values are dates |
| `reference` | the values are record IDs |
| `text` | long text: it belongs in the `NOTE` |
| `dependency` | `A -> B`: the value of A fixes the value of B in at least 99% of the records |
| `cooccurrence` | `a ~ b`: two values appear together far more than chance (normalized PMI of at least 0.5, in 5 records or more) |
| `anomaly` | `a ~ b` with a negative score: two values that appear together far less than chance, a rare combination |
| `burst` | a value that appears in far more of the newest records than its earlier average |
| `community` | records that hold together by the entities they share (label propagation), named by up to three of them; `score` is the share of their ties that stays inside |
| `hotspot` | the three most connected records (PageRank) |
| `link` | pairs that share no entity but at least three neighbours (Adamic-Adar) |
| `bridge` | a record holding the graph together: without it, its neighbourhood splits into parts (Tarjan) |
| `topic` | records whose notes read alike (their vectors), named by their top terms |
| `affinity` | two records whose notes read alike though the graph ties neither to the other |
| `duplicate` | two different binaries that share at least half of their chunks (`MinHash`). Chunks average 4 MiB, so only files of many MiB can match |
| `duplicate_text` | two notes/pages whose word shingles share at least half of their content (`MinHash`/LSH, method `minhash-text-v1`); only a report, never deletes |
| `duplicate_page` | two records with the same canonical text hash (`exact-text-v1`), e.g. the same page in PDF and markdown |

Six of them (`community` to `affinity`) read the shape of the graph and of the notes: two records are tied by each entity they share, rarer ones weighing more, and each record keeps its 32 strongest ties. They need 30 records.

**Proving an insight.** `PROVE INSIGHT <id|$param> ON <collection>` (role write: it appends a leaf) takes the `id` of a row and returns a bundle of level `L2d`, scope `derived-committed`, that `4alldb verify` checks offline: the engine reported this insight, computed by this method from the data at that time, and it has not been altered. It does **not** say the pattern is real or causal. An insight the data no longer shows gives `DRV-RULE-NOT-FOUND`.

Each row carries `id`, `collection`, `kind`, `subject`, `score`, `support`, `state`, `method`, `method_version`, `as_of` (records read) and `explanation` in the session language; everything but `explanation` is the same in en-US and pt-BR. Rows come in a fixed order, so the same data gives the same report.

**Rules.** An `entity` is `active` when the lower bound of the 95% Wilson interval of its repeat rate is at least 0.30, no value covers over 20% of the records (a hub) and the collection has at least 30 records. Once active it is kept until the upper bound falls below 0.20. A smaller collection gets `candidate` rows and the warning `DRV-SAMPLE-SMALL`. A field named like a credential, or whose values look like one (ADR-0042), is never read into a row. One pass reads at most 50 000 records (`DRV-SAMPLED`).

**What an active rule does.** With `derive = "auto"`, every later record writes its short values of that field as `Entity` nodes of the generated graph (ADR-0041), so the graph learns the shape of the data without a `GRAPH` part. The engine re-evaluates a collection whenever its size has doubled, so the cost per write is constant. With `suggest` (the default) nothing changes until you act on the report.

**Seeing the derived links.** `WITH DERIVED` adds, for the length of one query, the `HAS_<FIELD>` links that the active rules imply for records whose own graph lacks them (marked `_derived`). Nothing is stored and queries without it never change. The layer is built by the query itself, so it is never stale (`extra.derived.lag` is 0 and `FRESH` always holds); it costs one pass over the collections that have rules. `PROVE FIND ... WITH DERIVED` is refused (`EVD-SCOPE`).

**Acting on rules.** `SHOW GRAPH RULES` lists them. `PIN` keeps a field an active entity rule and `DROP` retires it for good, whatever the statistics say. `DERIVE REBUILD` forgets the unpinned history and evaluates again. `REGENERATE GRAPH` (admin) rewrites the generated graph of stored records with today's rules; only a record whose graph changes gets a new version and evidence leaf.

**Secrets.** A field that holds a credential-looking value in two writes is closed: nothing in it reaches the generated graph, the derived layer or an insight until an admin runs `UNMARK SECRET`. `MARK SECRET` closes one by hand; a dotted path closes its top-level field. The stored document is not changed, and graph nodes written before the field was closed stay until `REGENERATE GRAPH`. `SHOW SECRETS` lists paths, never values.

`RELATED TO` lists the records that share entities with one record, nearest first. A shared node weighs `ln(1 + records / records linked to it)`, so a rare entity counts more than a common one; a direct reference counts 1. Each row says what it shares (`via`). Entities linked to over 2 000 records are ignored.

```sql
DISCOVER ON books KIND dependency;
RELATED TO books ID '018f...' TOP 5;
```

## 28. Statement index

| Statement | Group | Role | Section |
|---|---|---|---|
| `CREATE COLLECTION` | collections | admin | 4 |
| `ALTER COLLECTION` | collections | admin | 4 |
| `DROP COLLECTION` | collections | admin | 4 |
| `SHOW COLLECTIONS` | collections | read | 4 |
| `DESCRIBE` | collections | read | 4 |
| `CREATE INDEX` | indexes | admin | 5 |
| `REBUILD INDEX` | indexes | admin | 5 |
| `DROP INDEX` | indexes | admin | 5 |
| `SHOW INDEXES` | indexes | read | 5 |
| `INSERT` | records | write | 6 |
| `GET` | records | read | 7 |
| `FIND IN` | records | read | 8 |
| `FIND COLLECTIONS` | system tables | read | 9 |
| `FIND BINARIES` | system tables | read | 9 |
| `FIND INDEXES` | system tables | read | 9 |
| `FIND NODES` | system tables | read | 9 |
| `FIND RELATIONSHIPS` | system tables | read | 9 |
| `FIND PASSAGES` | system tables | read | 9 |
| `FIND CHUNKS` | system tables | read | 9 |
| `UPDATE` | records | write / admin (multi) | 10 |
| `DELETE` | records | write / admin (multi) | 11 |
| `FETCH BINARY` | binaries | read | 12 |
| `GRAPH WRITE` | graph | write / admin (`FORCE`) | 13 |
| `CYPHER` | graph | read | 14 |
| `ALTER USER` | users | admin | 15 |
| `CREATE TOKEN` | tokens | admin | 16 |
| `REVOKE TOKEN` | tokens | admin | 16 |
| `SHOW TOKENS` | tokens | admin | 16 |
| `SET VERBOSITY` | session | read | 17 |
| `SET LANGUAGE` | session | read | 17 |
| `SET FORMAT` | session | read | 17 |
| `STATS` | administration | read | 18 |
| `EVIDENCE STATUS` | evidence | read | 29 |
| `EVIDENCE CHECKPOINT` | evidence | admin | 29 |
| `EVIDENCE CHECK` | evidence | admin | 29 |
| `PROVE RECORD` | evidence | read | 29 |
| `PROVE ABSENCE RECORD` | evidence | read | 29 |
| `PROVE FIND` | evidence | read | 29 |
| `DISCOVER` | discovery | read | 30 |
| `RELATED TO` | discovery | read | 30 |
| `PROVE INSIGHT` | discovery | write | 30 |
| `SHOW GRAPH RULES` | discovery | read | 30 |
| `DERIVE STATUS` | discovery | read | 30 |
| `DERIVE REBUILD` | discovery | admin | 30 |
| `PIN GRAPH RULE` | discovery | admin | 30 |
| `DROP GRAPH RULE` | discovery | admin | 30 |
| `REGENERATE GRAPH` | graph | admin | 30 |
| `MARK SECRET` | security | admin | 30 |
| `UNMARK SECRET` | security | admin | 30 |
| `SHOW SECRETS` | security | admin | 30 |
| `REINDEX` | administration | admin | 18 |
| `COMPACT` | administration | admin | 18 |
| `BACKUP TO` | administration | admin | 18 |
| `HELP` | administration | read | 18 |
| `EXPLAIN` | prefix | role of the inner statement | 2 |

Every statement in the grammar of [docs/spec/4ql.ebnf](../spec/4ql.ebnf) appears in this index, and every row above has a syntax, a description and an example in its section.
