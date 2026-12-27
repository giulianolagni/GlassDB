# GlassDB Architecture

GlassDB is a small transactional database engine: one table, an on-disk B+Tree
keyed by an `INT PRIMARY KEY`, a write-ahead log, and a telemetry stream that
drives a browser visualizer. This document describes what the code does; the
source of truth is `crates/engine`.

Contents:

1. [Workspace and backends](#1-workspace-and-backends)
2. [On-disk page layout](#2-on-disk-page-layout)
3. [WAL frame layout](#3-wal-frame-layout)
4. [Write path: NO-STEAL with a strict WAL](#4-write-path-no-steal-with-a-strict-wal)
5. [Crash recovery](#5-crash-recovery)
6. [Telemetry pipeline](#6-telemetry-pipeline)

## 1. Workspace and backends

```text
  +------------------------+        +----------------------------------+
  | crates/cli             |        | web  (React + TS + Vite)         |
  | binary: glassdb        |        | SQL console, tree, pool, hex, WAL|
  | REPL, meta-commands    |        +----------------+-----------------+
  +-----------+------------+                         | JSON strings
              |                     +----------------v-----------------+
              |                     | crates/wasm  (wasm-bindgen)      |
              |                     | GlassDbWasm -> Session           |
              |                     +----------------+-----------------+
              |                                      |
  +-----------v--------------------------------------v-----------------+
  | crates/engine                                                      |
  |                                                                    |
  |  sql (lexer -> parser -> executor)                                 |
  |        |                                                           |
  |  Database  (transactions, checkpoint, recovery, fault injection)   |
  |        |                       |                                   |
  |  B+Tree over overlay       WalManager (LSN, tx ids, frames)        |
  |        |                       |                                   |
  |  BufferPool (LRU, pins)        |                                   |
  |        |                       |                                   |
  |  Pager (header, freelist)      |                                   |
  |        |                       |                                   |
  |  trait StorageBackend      trait WalBackend                        |
  |    MemoryBackend             MemoryWalBackend   (all targets)      |
  |    FileBackend               FileWalBackend     (non-wasm only)    |
  +--------------------------------------------------------------------+
```

All engine I/O goes through two traits.

| Trait | Operations | Contract |
|---|---|---|
| `StorageBackend` | `read_page`, `write_page`, `sync`, `page_count`, `truncate` | Fixed 4096-byte pages. Writing at `page_count` appends. |
| `WalBackend` | `append`, `read_all`, `sync`, `truncate`, `len` | Append-only byte stream. |

The file backends live in the engine behind `cfg(not(target_arch = "wasm32"))`
and call `File::sync_all()`. The CLI stores the log next to the database as
`<db>.wal` (`mydb.db` -> `mydb.db.wal`). The WASM build uses the memory
backends, so the browser database is volatile; a "crash" there discards the
engine's RAM state and keeps the in-memory "disk" and log.

## 2. On-disk page layout

Every page is exactly **4096 bytes**. All persisted integers are
**little-endian**. Offsets below are half-open: `[a..b]` covers bytes `a` to
`b - 1`.

### 2.1 Page 0: database header and catalog

```text
 offset   size  field                 type
 +------+------+---------------------+------------------------------------+
 |    0 |    8 | magic               | b"GLASSDB\0"                       |
 |    8 |    2 | format version      | u16 = 1                            |
 |   10 |    2 | page size           | u16 = 4096                         |
 |   12 |    4 | root_page_id        | u32   (0 = empty tree)             |
 |   16 |    4 | page_count          | u32   (header page included)       |
 |   20 |    4 | freelist_head       | u32   (0 = empty)                  |
 |   24 |    4 | max_keys_per_node   | u32                                |
 |   28 |    8 | last_checkpoint_lsn | u64                                |
 +------+------+---------------------+------------------------------------+
 |   36 | 4060 | catalog, then zeros                                      |
 +------+------+----------------------------------------------------------+
```

The catalog holds at most one table. Four zero bytes at `[36..40]` mean "no
table".

```text
 [36..40]  magic        b"GCAT"
 [40..42]  version      u16 = 1
 [42..44]  payload_len  u16
 [44.. ]   payload:
             name_len u16, name (UTF-8)
             column_count u16
             per column: name_len u16, name, type u8, flags u8
                         type:  1 = INT, 2 = TEXT, 3 = BOOL
                         flags: bit 0 = PRIMARY KEY
```

`max_keys_per_node` is fixed when the database is created. Small values make
splits easy to see; the native default is 339, the most an internal page can
hold.

### 2.2 Common B+Tree page header `[0..16]`

```text
  0      1      2             4                    8
  +------+------+-------------+--------------------+
  | type |flags | num_keys    | parent_page_id     |
  | u8   | u8   | u16         | u32 (0 = root)     |
  +------+------+-------------+--------------------+
  8                           12                   16
  +---------------------------+--------------------+
  | next_leaf_page_id         | free_space_offset  |
  | u32 (leaves; 0 = last)    | u32                |
  +---------------------------+--------------------+

  type: 1 = Internal, 2 = Leaf, 3 = Free
```

Node bodies are packed sequentially. There is no slot directory:
`free_space_offset` is the offset where the serialized content ends, decoding
rejects a page where the two disagree, and every byte after it is zero. A node
is decoded, modified in memory and re-encoded as a whole.

### 2.3 Internal page (`type = 1`)

```text
  16     20            28     32            40
  +------+-------------+------+-------------+------+-----+---------+------+
  |  c0  |     k0      |  c1  |     k1      |  c2  | ... |  k(n-1) |  cn  |
  | u32  |     i64     | u32  |     i64     | u32  |     |   i64   | u32  |
  +------+-------------+------+-------------+------+-----+---------+------+
                                                       free_space_offset ^

  n = num_keys, content size = 20 + 12 * n, at most 339 keys

  c0 : keys <  k0
  ci : k(i-1) <= keys < ki
  cn : keys >= k(n-1)
```

### 2.4 Leaf page (`type = 2`)

```text
  16            24          28
  +-------------+-----------+----------------+-----+-------------------+
  | key (i64)   | len (u32) | value (len B)  | ... | zeros up to 4096  |
  +-------------+-----------+----------------+-----+-------------------+
  \______________ repeated num_keys times ___/

  largest value: 4096 - 16 - 12 = 4068 bytes
```

Keys are strictly increasing. `next_leaf_page_id` chains leaves left to right
for range scans. The primary key is the B+Tree key, so a value holds only the
other columns, in schema order, each as a type tag followed by an `i64`, a
`u16` length plus UTF-8 bytes, or one boolean byte.

### 2.5 Free page (`type = 3`)

```text
  0      1                  8                  12
  +------+------------------+------------------+--------------------------+
  |  3   | zeros            | next free page   | zeros                    |
  |  u8  |                  | u32 (0 = end)    |                          |
  +------+------------------+------------------+--------------------------+
```

The freelist is LIFO: `freelist_head` in page 0 points to the last page freed,
and allocation reuses it before growing the file.

### 2.6 Splits and rebalancing

- A node splits when it exceeds `max_keys_per_node` or 4096 bytes.
- A leaf normally splits in two, as close to the middle as both limits allow.
  When large values make every two-way cut overflow, it splits into three.
- An internal split moves the middle key up; it stays in neither half.
- Deletion borrows from a sibling, otherwise merges, and collapses the root
  when it no longer holds anything. With large values a leaf may stay under
  the minimum (but non-empty) if no borrow or merge fits.

## 3. WAL frame layout

The log is a plain sequence of frames with no file header.

```text
 offset  0             8             16     17           21            25
         +-------------+-------------+------+------------+-------------+
         | lsn  u64    | tx_id  u64  | type | page_id    | payload_len |
         |             |             | u8   | u32        | u32         |
         +-------------+-------------+------+------------+-------------+
         25                                 25 + payload_len
         +----------------------------------+--------------+
         | payload (payload_len bytes)      | crc32  u32   |
         +----------------------------------+--------------+
          \_ crc32 covers every byte of the frame before it _/
```

| `record_type` | Name | `page_id` | Payload | Frame size |
|---|---|---|---|---|
| 1 | `BEGIN` | 0 | none | 29 B |
| 2 | `PAGE_WRITE` | page | full 4096-byte after-image | 4125 B |
| 3 | `COMMIT` | 0 | none | 29 B |
| 4 | `ROLLBACK` | 0 | none | 29 B |
| 5 | `CHECKPOINT` | 0 | none | 29 B |

An LSN is a monotonically increasing counter, not a byte offset. Within a
running process it never goes back, even after a truncation. After a reopen,
numbering continues from the last valid frame or the checkpoint LSN, so LSNs of
a discarded tail may be reassigned. `CHECKPOINT` frames carry `tx_id = 0`. A frame with
a bad CRC, unknown type or impossible length is invalid.

## 4. Write path: NO-STEAL with a strict WAL

Uncommitted changes never leave transaction-private memory. A transaction
keeps a shadow header, a shadow catalog and a set of staged page images; the
B+Tree runs on a throwaway buffer pool layered over them (`overlay.rs`). The
log is redo-only, so there is no undo to perform.

```text
 transaction memory          WAL                  shared pool       .db file
 ------------------          ---                  -----------       --------
 BEGIN --------------------> BEGIN
 INSERT / DELETE
   staged pages +
   shadow header
 COMMIT -------------------> PAGE_WRITE  (each staged page)
                             PAGE_WRITE  (page 0, only if header/catalog changed)
                             COMMIT
                             sync()  <==== durability point
                                        |
                                        +-------> install pages
                                                  (dirty, with page_lsn)
                                        +-------> adopt header/catalog in RAM
                                                        |
                                  eviction, if page_lsn <= synced_lsn
                                                        +-----------> write page

 ROLLBACK -----------------> ROLLBACK, sync()     (pool and .db untouched)
```

Rules that follow:

- **No dirty page reaches `.db` before its WAL frame is durable.** The pool
  refuses the write (`WalRuleViolation`) if `page_lsn > synced_lsn`.
- Committed dirty pages **may** reach `.db` before a checkpoint, through
  eviction. That is safe because their frames are already synced.
- **During normal operation page 0 is written only by a checkpoint**; commit
  keeps the new header in memory. The other writers of page 0 are database
  initialisation, recovery replaying a logged page-0 image, and the repair on
  open that adopts the file's page count after an interrupted append.
- If anything fails before `COMMIT` is durable, the log is cut back to the
  start of the transaction. If something fails after it, the database is
  *poisoned* and refuses work until it is recovered.

### Checkpoint

```text
 1. write every dirty pool page to .db, then page 0 (current root and
    catalog, previous checkpoint LSN) ............ sync .db
 2. write page 0 with last_checkpoint_lsn = L .... sync .db
 3. append CHECKPOINT (lsn = L) .................. sync WAL
 4. truncate the WAL to 0 bytes
```

Data pages are made durable before page 0 claims the checkpoint; otherwise
recovery could skip log records that were still needed. A checkpoint is
rejected while a transaction is open, and a failed one poisons the database.

## 5. Crash recovery

Recovery runs on every open and on `.recover`.

```text
 read page 0 ----------> checkpoint_lsn   (rejects non-GlassDB files first)
        |
        v
 scan WAL from byte 0, frame by frame, checking length, CRC32 and type
        |
        +--> first invalid frame: stop, truncate the log at that offset
        v
 sync the WAL          (frames may still be only in the OS cache)
        |
        v
 classify transactions
   replay  : has COMMIT with lsn > checkpoint_lsn, and no ROLLBACK
   discard : no COMMIT, or rolled back
        |
        v
 apply PAGE_WRITE images of replay transactions, in log order
   (grow the file when needed)
        |
        v
 sync .db, restore the LSN and transaction id counters
        |
        v
 reload header and catalog; return a RecoveryReport
```

`RecoveryReport` lists replayed and discarded transactions, replayed pages,
truncated bytes and whether a damaged tail was found. Replaying full page
images is idempotent, so a crash during recovery is handled by running it
again. Recovery does not empty the log; the next checkpoint does.

**Limit.** The log only redoes. A torn tail drops its transaction cleanly,
because that transaction's pages cannot have reached `.db` yet. If bytes that
were already synced rot later, pages of the dropped transaction may already
have been evicted to the file and cannot be undone.

### Fault injection

`FaultInjector` simulates power loss at `MidSplit`, `BeforeCommitSync`,
`AfterCommitSyncBeforeDbFlush` and `CorruptWalTail` (truncated or bit-flipped
final frame). The crash tests use it to check that each transaction is applied
entirely or not at all.

## 6. Telemetry pipeline

```text
 engine layers                 crates/wasm                 web
 -------------                 -----------                 ---
 Database, WalManager,         Session serializes          wasmClient.ts parses
 BufferPool, B+Tree            { result, events,           (unsafe integers kept
        |                        state, diskState }         as strings)
        v                             |                          |
 TraceCollector  --> Vec<TraceEvent> -+--> JSON string ----------+
                                                                 v
 Database::inspect_state() --> DbStateSnapshot          replay.ts: timeline of
 Database::inspect_page_hex() --> annotated bytes       events + before/after
                                                        snapshots per statement
                                                                 v
                                                        time-travel X-Ray UI
```

Events are recorded only during `execute`, `simulate_crash` and `recover`.
They serialize as tagged JSON, for example
`{"type":"BufferEvict","page_id":3,"dirty":true}`.

| Group | Events |
|---|---|
| SQL and transactions | `QueryParsed`, `TxBegin`, `TxCommit`, `TxRollback` |
| WAL | `WalAppend`, `WalSync` |
| Buffer and pages | `BufferHit`, `BufferMiss`, `BufferEvict`, `PageRead`, `PageWrite` |
| B+Tree | `NodeVisit`, `NodeSplit`, `NodeMerge` |
| Durability | `CheckpointStart`, `CheckpointFlush`, `CrashSimulated`, `RecoveryStart`, `RecoveryReplay`, `RecoveryDiscard` |

**Event order is not always execution order.** For an autocommit `INSERT` or
`DELETE`, the engine computes the tree change first and logs it afterwards. The
collector holds back the tree and buffer events until the commit record is
durable, so the stream shows write-ahead order: when a change becomes real, not
when it was computed. Inside an explicit transaction, and for failed
statements, nothing is reordered.

The UI does not simulate the engine: the tree, LRU pool, page bytes and WAL
timeline all come from snapshots and events produced by the WASM build. During
time travel it shows the real snapshot from before or after the statement and
highlights the pages named by the events.
