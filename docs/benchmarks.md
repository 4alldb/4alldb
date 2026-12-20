# Benchmarks (NFR-01, NFR-02)

Machine: Intel Core i5-7200U (2 cores / 4 threads, 2.5 GHz), 19 GiB RAM, **rotational SATA disk** (fsync ≈ 99 ms). The reference machine is 8 cores + NVMe; numbers that depend on the disk were also measured with the data directory in RAM (`/dev/shm`) to separate software cost from disk latency. Release build, Rust 1.100.

| Target (vision) | Result | Status | How |
|---|---|---|---|
| Executable < 50 MB with embedding table | **16.9 MB** (`4alldbd`), 2.9 MB (`4alldb`); only libc/libm/libgcc_s | met | `scripts/check_release.sh` |
| Idle memory < 64 MB (no indexes/caches) | < 64 MiB (asserted) | met | TEST-PERF-idle-002 (E2E) |
| Startup < 1 s, empty database | < 1 s (asserted, includes creating the first admin) | met | TEST-PERF-start-003 (E2E) |
| GET by ID p99 < 1 ms (local, 100 000 records, TCP) | **p99 298 µs** (HDD), 174 µs (RAM); p50 ≈ 124 µs | met | TEST-PERF-get-004 |
| ≥ 1 000 single inserts/s, more in batches | **6/s on this HDD** (each commit waits for fsync ≈ 99 ms ×2); **1 443/s in RAM**; batches of 1 000: 3 016/s (HDD), 6 168/s (RAM) | met in RAM; **not met on this disk** | TEST-LOAD-insert-005 |
| Embed one 200-word passage < 1 ms, 1 core | **98 µs** | met | TEST-PERF-embed-006 |
| NOTE NEAR top-10 over 1 M vectors, p95 < 20 ms | **1 000 000 vectors (256-d): p95 0.99 ms**; graph build 1 663 s (one thread); 100 000: p95 0.75 ms, build 117 s | met | TEST-PERF-near-007 |
| Binary upload at `fast` ≥ 200 MB/s | **136 MB/s** (4 GiB, peak RSS 221 MiB) | **not met on this machine** | TEST-PERF-upload-008 (ADR-0006) |

## Targets not reached, with reasons
- **Single inserts on this disk:** a committed record must survive power loss (NFR-03), so each single insert waits for the disk to sync. A rotational disk syncs about 10 times per second; no software change can make *sequential durable* single inserts exceed that. On a RAM disk (an upper bound for NVMe) the same code reaches 1 443 inserts/s. Batches amortize the sync (3 016/s on the HDD).
- **Upload throughput:** CPU-bound on 2 physical cores shared by chunking, hashing, zstd and the writer, and write-bound on the SATA disk (55 MB/s without compression). Pipeline and measurements in ADR-0006; to be re-measured on the reference machine.

## Search quality (vision §10.2)
recall@5 = 0.891, MRR = 0.823 on 40 notes / 46 queries in en-US and pt-BR (ADR-0005). HNSW recall@10 ≥ 0.95 against exact search (TEST-INT-find-045).

## Storage layouts: file vs segmented (ADR-0047, FR-127)
Machine as above (rotational SATA disk, fsync ≈ 99 ms), debug test build, core engine directly (no TCP), 300 single-record inserts and 300 GETs by ID per layout (`TEST-PERF-storage-120`, `crates/fouralldb-core/tests/engine_storage.rs`):

| Layout | inserts/s (single, durable) | GET p50 | GET p99 |
|---|---|---|---|
| `file` (`db.redb`) | **4.6/s** | 0.0618 ms | 0.3962 ms |
| `segmented` (64 MiB segments, `db.redb.d/`) | **3.7/s** | 0.0639 ms | 0.6513 ms |

The segment directory adds one manifest write + directory fsync per commit and one file lookup per segment boundary, so it is ~20% slower on this disk while keeping GET under 1 ms. The rclone case (`TEST-E2E-storage-103`, ignored by default) mounts a local remote with `--vfs-cache-mode full`; when FUSE is unavailable the test skips. In rclone VFS, fsync only guarantees the local cache: uploads are asynchronous and a machine crash can lose commits not yet uploaded (the warning text shown by the server/CLI).

## JOIN (ADR-0050, FR-133)

`TMPDIR=/dev/shm cargo test --release -p fouralldb-core --test join_bench -- --ignored --nocapture`,
10,000 orders joined to 100,000 customers by a normalized name, 10 runs (2026-12-20, 4 cores, debug-free release).

| Query | p50 | p95 |
|---|---|---|
| all roots, `LIMIT 100` | 113 ms | 1,136 ms (the first run builds the key index) |
| joined side filtered (`WHERE c.DOC.city = 'Rio'`) | 161 ms | 169 ms |
| root filtered (`WHERE o.DOC.no < 100`) | 46 ms | 46 ms |
| plain scan of the 100,000 customers, no JOIN | 469 ms | 586 ms |

The key index of the joined collection is built once (about 1.1 s here) and reused until the next
write to the database; before the cache every query took about 1.1 s. A write never reads it.
