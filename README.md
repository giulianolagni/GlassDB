# GlassDB

[![CI](https://github.com/giulianolagni/GlassDB/actions/workflows/ci.yml/badge.svg)](https://github.com/giulianolagni/GlassDB/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/giulianolagni/GlassDB)](https://github.com/giulianolagni/GlassDB/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![ko-fi](https://ko-fi.com/img/githubbutton_sm.svg)](https://ko-fi.com/giulianochiochetta)

A database engine written from scratch in Rust, with a native CLI and a WebAssembly X-Ray visualizer that shows every page, split and log record as it happens.

### ▶ [**Launch Live X-Ray Demo**](https://giulianolagni.github.io/GlassDB/)

<!--
  DEMO SLOT
  Option A: record the X-Ray (a split preset, then crash + recover), save it as
            docs/demo.gif and replace this comment with:
            ![GlassDB X-Ray demo](docs/demo.gif)
  Option B: edit this file on github.com, drag an .mp4 into the editor and keep
            the user-attachments URL that GitHub inserts, on its own line.
-->

## Built from scratch

No SQLite, RocksDB, sled, redb, `sqlparser` or B-Tree crates.

- **Fixed 4 KB pager and freelist**: little-endian binary format with a documented layout.
- **LRU buffer pool** with pinning and dirty tracking.
- **On-disk B+Tree**: splits, 3-way splits for large values, range scans over chained leaves, borrow, merge and root collapse.
- **CRC32 write-ahead log and NO-STEAL ACID transactions**: no page reaches the database file before its log record is synced.
- **Crash recovery and a deterministic fault injector**: power loss mid-split, before commit sync, after commit sync, and torn or bit-flipped log tails.
- **Custom recursive-descent Mini-SQL engine**: `CREATE TABLE`, `INSERT`, `SELECT`, `DELETE`, `BEGIN`, `COMMIT`, `ROLLBACK`, `CHECKPOINT`, `EXPLAIN`.
- **Real-time WASM X-Ray visualizer**: B+Tree in SVG, LRU pool, 4 KB disk map, 4096 B hex inspector, WAL timeline, power-loss simulation and 4 one-click presets. The interface is in Portuguese.

GlassDB is built for learning and inspection, not production. A database holds **one table**, with an `INT PRIMARY KEY` and `INT`, `TEXT` or `BOOL` columns.

## Benchmarks

Native CLI, release build, `.bench 20000`, Windows NTFS with real `fsync`:

| Metric | Value |
|---|---|
| Insert + commit (20,000 rows, WAL `fsync`) | `526.95 ms` (`37,954 rows/s`) |
| Checkpoint flush | `12.16 ms` |
| Durable insert total | `539.12 ms` (`37,098 rows/s`) |
| Point lookups (20,000 lookups, warm pool) | `197.71 ms` (`101,156 ops/s`) |
| Range scan (100 rows via leaf chain) | `0.022 ms` (`4,651,163 rows/s`) |
| Tree depth / Pages (4 KB) | `2` / `231` |
| WASM binary (`release`, `opt-level = "z"`) | `280 KiB` raw / `129 KiB` gzipped |

All 20,000 rows are inserted in a single transaction (one commit), so the insert rate is not a per-row durable commit rate. Lookups and the range scan run right after the load, with warm caches: the 64-frame buffer pool holds only part of the 231 pages, and the OS file cache serves the rest.

## Command line

Download a binary from [Releases](https://github.com/giulianolagni/GlassDB/releases), or build it with `cargo build --release -p glassdb-cli` (the binary is `target/release/glassdb`).

```sh
# Interactive shell; creates mydb.db and its log, mydb.db.wal
glassdb --db mydb.db

# Run statements and meta-commands, then exit
glassdb --db mydb.db -c "CREATE TABLE users (id INT PRIMARY KEY, name TEXT); INSERT INTO users VALUES (1, 'Ada'); SELECT * FROM users; .tree"
```

Options: `--max-keys <n>` (keys per node, stored when the database is created) and `--pool-size <n>` (buffer pool frames, default 64).

| Meta-command | Effect |
|---|---|
| `.tree` | B+Tree structure |
| `.pages` | Page map (disk vs RAM) and buffer pool statistics |
| `.wal` | Write-ahead log timeline |
| `.hex <page> [ram\|disk]` | Hexdump of a page (default `ram`) |
| `.checkpoint` | Write dirty pages to the database and empty the log |
| `.crash` | Simulate a power failure |
| `.recover` | Recover after `.crash` |
| `.bench <n>` | Insert, look up and scan `n` rows of table `bench` (needs an empty database or one holding only `bench`) |
| `.help`, `.exit` | List the commands, leave |

`.crash` and `.recover` act on the running process, so use them in the same shell session or `-c` script.

## Development

Requires stable Rust with the `wasm32-unknown-unknown` target, [`wasm-pack`](https://github.com/rustwasm/wasm-pack) and Node.js 22.12+ (22.x) or 24+ (CI uses 26).

```sh
cargo test --workspace

# The web app imports the generated package, so build it first
wasm-pack build crates/wasm --target web --release

cd web
npm ci
npm run dev

# End-to-end tests run against the production bundle
npx playwright install chromium
npm run build
npm run test:e2e
```

## Documentation

- [ARCHITECTURE.md](ARCHITECTURE.md): binary formats, write path, recovery and telemetry.
- [CHANGELOG.md](CHANGELOG.md): changes per version.
- [LICENSE](LICENSE): MIT.
