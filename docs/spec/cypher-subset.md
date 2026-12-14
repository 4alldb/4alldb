# Cypher subset — 4alldb v1

Reference: openCypher 9. Anything not listed → `4QL-CYPHER-UNSUPPORTED` naming the feature.

| Context | Allowed clauses |
|---|---|
| G of INSERT/UPDATE (write) | `MATCH`, `OPTIONAL MATCH`, `WHERE`, `WITH`, `CREATE`, `MERGE` (no `ON CREATE/ON MATCH` in v1), `SET` (property `=`, `+=`, label `:L`) |
| `CYPHER $$…$$` and `GRAPH MATCH` (read) | `MATCH`, `OPTIONAL MATCH`, `WHERE`, `WITH`, `RETURN [DISTINCT]`, `ORDER BY`, `SKIP`, `LIMIT` |
| `GRAPH WRITE` (Mode::Graph, FR-72) | `MATCH`, `OPTIONAL MATCH`, `WHERE`, `WITH`, `CREATE`, `MERGE`, `SET` (props, labels), `REMOVE` (props, labels), `DELETE`, `DETACH DELETE` |

- Patterns: `(v:L1:L2 {k: expr})`, `-[r:T {..}]->`, `<-[..]-`, `-[..]-`, variable length `*min..max` with max ≤ `max_path_hops` (default 10); `*` without upper bound rejected.
- Expressions: literals (int, float, string, bool, null, list, map), `$param`, `v.prop`, `= <> < <= > >=`, `AND OR NOT XOR`, `IS [NOT] NULL`, `IN`, `STARTS WITH`, `ENDS WITH`, `CONTAINS`, `+ - * / %`.
- Functions: `count`, `collect`, `min`, `max`, `sum`, `avg`, `id`, `labels`, `type`, `size`, `toLower`, `toUpper`.
- `self` is a reserved variable bound to the anchor node (write G must reference it; `GRAPH MATCH` binds it per candidate record).
- Rejected everywhere except `GRAPH WRITE`: `DELETE`, `DETACH DELETE`, `REMOVE`. Still rejected: `CALL`, `UNWIND`, `FOREACH`, `LOAD CSV`, `UNION`, `CASE`, list comprehensions, path variables `p = …`, `shortestPath`.
- Ownership: write G may `SET` only elements owned by its record (incl. `self`); elements created by `CREATE`/creating `MERGE` become owned; a `MERGE` that matches stays shared.
- GRAPH WRITE ownership (FR-71/72, ADR-0014): free elements (`owner = Uuid::nil()`) freely; record-owned or legacy (`owner = null`) only with FORCE + admin; anchors (`Record`), reserved labels (`Binary`, `MediaType`) and rel types (`HAS_BINARY`, `OF_TYPE`) are never valid targets (`GRF-FORBIDDEN`), even with FORCE; record→free edges allowed (edge owned by the record; the free node stays free); affected = created+updated+removed+deleted (EXPECT/MAX per ADR-0013).
