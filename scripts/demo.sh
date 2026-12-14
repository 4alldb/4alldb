#!/usr/bin/env bash
# @id TEST-E2E-T1-demo-008 @type E2E-T1
# Demo (vision §12.7): starts a server, creates a collection, inserts records with and without
# binaries and runs each kind of query at each verbosity level.
#   scripts/demo.sh [BIN_DIR]   (default: target/release, else target/debug)
set -euo pipefail
cd "$(dirname "$0")/.."
BIN=${1:-}
if [ -z "$BIN" ]; then BIN=target/release; [ -x "$BIN/4alldbd" ] || BIN=target/debug; fi
[ -x "$BIN/4alldbd" ] || cargo build -q -p fouralldb-server -p fouralldb-cli
WORK=$(mktemp -d)
trap 'kill "$SRV" 2>/dev/null || true; wait "$SRV" 2>/dev/null || true; rm -rf "$WORK"' EXIT
export FOURALLDB_ADMIN_PASSWORD="demo-password-123" FOURALLDB_PASSWORD="demo-password-123"
"$BIN/4alldbd" --port 0 --data-dir "$WORK/data" > "$WORK/server.log" 2>&1 &
SRV=$!
for _ in $(seq 100); do grep -q "is ready on" "$WORK/server.log" && break; sleep 0.1; done
PORT=$(sed -n 's/.*is ready on .*:\([0-9]*\)\..*/\1/p' "$WORK/server.log" | head -1)
[ -n "$PORT" ] || { cat "$WORK/server.log"; exit 1; }
q() { echo; echo "4alldb> $1"; "$BIN/4alldb" --port "$PORT" --user admin "${@:2}" -c "$1"; }

# Demo files: a small synthetic JPEG header and a text file (no personal data).
printf '\xff\xd8\xff\xc0\x00\x0b\x08\x07\x08\x04\xb0\x01\x01\x11\x00\xff\xd9' > "$WORK/dune_cover.jpg"
head -c 20000 /dev/zero | tr '\0' 'x' > "$WORK/notes.txt"

q "CREATE COLLECTION books COMPRESSION fast"
q "INSERT INTO books DOC {\"title\": \"Dune\", \"year\": 1965, \"tags\": [\"science fiction\"]} NOTE \"A science fiction novel about politics, religion and ecology on a desert planet.\" GRAPH \$\$ SET self:Book MERGE (a:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a) \$\$ BINARY STREAM '$WORK/dune_cover.jpg'"
q "INSERT INTO books DOC {\"title\": \"Dune Messiah\", \"year\": 1969} NOTE \"The emperor of a desert planet faces conspiracies.\" GRAPH \$\$ SET self:Book MERGE (a:Author {name: 'Frank Herbert'}) CREATE (self)-[:WRITTEN_BY]->(a) \$\$"
q "INSERT INTO books DOC {\"title\": \"Emma\", \"year\": 1815} NOTE \"Uma comédia de costumes sobre casamentos numa vila inglesa.\" GRAPH \$\$ SET self:Book MERGE (a:Author {name: 'Jane Austen'}) CREATE (self)-[:WRITTEN_BY]->(a) \$\$ BINARY STREAM '$WORK/notes.txt' COMPRESSION high"
q "CREATE INDEX ON books (year)"
for v in quiet brief full debug; do
  q "FIND IN books WHERE DOC.year < 1970 AND NOTE NEAR \"politics on a desert world\" MIN SCORE 0.2 AND GRAPH MATCH (self)-[:WRITTEN_BY]->(:Author {name: 'Frank Herbert'}) RETURN DOC.title, SCORE, BINARY.size ORDER BY SCORE DESC LIMIT 10 VERBOSITY $v"
done
ID=$("$BIN/4alldb" --port "$PORT" --user admin --json -c "FIND IN books WHERE DOC.title = 'Dune' VERBOSITY quiet" | sed -n 's/.*"ids":\["\([0-9A-Z]*\)".*/\1/p')
for v in quiet brief full debug; do q "GET FROM books ID '$ID' VERBOSITY $v"; done
q "GET FROM books ID '$ID'" --json
q "FETCH BINARY FROM books ID '$ID' RANGE 0..10 TO '$WORK/cover_part.jpg'"
q "UPDATE books ID '$ID' SET DOC.rating = 5"
q "CYPHER \$\$ MATCH (b:Book)-[:WRITTEN_BY]->(a:Author) RETURN a.name, count(b) ORDER BY a.name \$\$"
q "EXPLAIN FIND IN books WHERE DOC.year = 1965"
q "FIND IN books WHERE NOTE NEAR \"casamento na vila\" RETURN DOC.title, SCORE LIMIT 1" --lang pt-BR
q "DESCRIBE books"
q "SHOW COLLECTIONS"
q "HELP FIND"
q "STATS" --json
q "DELETE FROM books WHERE DOC.year < 1900"
q "DELETE FROM books" || echo "(expected error: DELETE without WHERE needs ALL)"
echo; echo "demo: ok"
