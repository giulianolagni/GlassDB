/**
 * Espelho do JSON serializado por `crates/wasm` e `crates/engine`.
 * Os nomes dos campos são exatamente os do Rust.
 */

/**
 * `i64` do motor. Chega como número JSON; valores fora de
 * `Number.MAX_SAFE_INTEGER` são mantidos como texto por `wasmClient` para não
 * perder dígitos.
 */
export type Int64 = number | string;

/** Retorno de `engine_version()`. */
export type EngineVersion = string;
/** Retorno de `ping()`. */
export type PingResponse = "pong";

export type SqlValue = Int64 | boolean;
export type ColumnType = "Int" | "Text" | "Bool";

export interface ColumnDef {
  name: string;
  col_type: ColumnType;
  is_primary_key: boolean;
}

export interface TableSchema {
  name: string;
  columns: ColumnDef[];
}

export interface HeaderSnapshot {
  root_page_id: number;
  page_count: number;
  freelist_head: number;
  max_keys_per_node: number;
  last_checkpoint_lsn: number;
}

export type NodeType = "INTERNAL" | "LEAF";

export interface LeafEntryPreview {
  key: Int64;
  preview: string;
}

export interface TreeNodeSnapshot {
  page_id: number;
  node_type: NodeType;
  level: number;
  parent_page_id: number;
  next_leaf_page_id: number;
  keys: Int64[];
  children: number[];
  free_space_offset: number;
  entries: LeafEntryPreview[];
}

export interface TreeSnapshot {
  depth: number;
  node_count: number;
  leaf_count: number;
  root_page_id: number;
  nodes: TreeNodeSnapshot[];
}

export interface FrameSnapshot {
  page_id: number;
  dirty: boolean;
  pin_count: number;
  lsn: number;
}

export interface BufferPoolSnapshot {
  capacity: number;
  hits: number;
  misses: number;
  evictions: number;
  frames: FrameSnapshot[];
}

export type PageType = "HEADER" | "INTERNAL" | "LEAF" | "FREE" | "UNALLOCATED";

export interface DiskPageSnapshot {
  page_id: number;
  disk_page_type: PageType;
  ram_page_type: PageType;
  in_ram: boolean;
  dirty: boolean;
  out_of_sync: boolean;
}

export interface DiskSnapshot {
  page_count: number;
  last_checkpoint_lsn: number;
  pages: DiskPageSnapshot[];
}

export type WalRecordType =
  | "BEGIN"
  | "PAGE_WRITE"
  | "COMMIT"
  | "ROLLBACK"
  | "CHECKPOINT";

export interface WalEntrySummary {
  lsn: number;
  tx_id: number;
  record_type: WalRecordType;
  page_id: number;
  payload_len: number;
  crc32: number;
  crc_valid: boolean;
  synced: boolean;
  checkpointed: boolean;
}

export interface WalSnapshot {
  next_lsn: number;
  last_synced_lsn: number;
  last_checkpoint_lsn: number;
  size_bytes: number;
  corrupt_tail: boolean;
  entries: WalEntrySummary[];
}

export interface DbStateSnapshot {
  schema: TableSchema | null;
  crashed: boolean;
  active_tx_id: number | null;
  header: HeaderSnapshot;
  tree: TreeSnapshot;
  buffer_pool: BufferPoolSnapshot;
  disk: DiskSnapshot;
  wal: WalSnapshot;
}

export type TraceEvent =
  | { type: "QueryParsed"; sql: string; command: string }
  | {
      type: "WalAppend";
      lsn: number;
      tx_id: number;
      record_type: WalRecordType;
      page_id: number;
      payload_len: number;
    }
  | { type: "WalSync"; up_to_lsn: number }
  | { type: "BufferHit"; page_id: number }
  | { type: "BufferMiss"; page_id: number }
  | { type: "BufferEvict"; page_id: number; dirty: boolean }
  | { type: "PageRead"; page_id: number; source: "disk" | "tx" }
  | { type: "PageWrite"; page_id: number; target: "ram" | "disk" }
  | {
      type: "NodeVisit";
      page_id: number;
      node_type: NodeType;
      keys: Int64[];
      depth: number;
    }
  | {
      type: "NodeSplit";
      page_id: number;
      new_page_id: number;
      promoted_key: Int64;
      node_type: NodeType;
    }
  | {
      type: "NodeMerge";
      left_page_id: number;
      right_page_id: number;
      node_type: NodeType;
    }
  | { type: "TxBegin"; tx_id: number }
  | { type: "TxCommit"; tx_id: number; pages_written: number }
  | { type: "TxRollback"; tx_id: number }
  | { type: "CheckpointStart"; last_checkpoint_lsn: number }
  | {
      type: "CheckpointFlush";
      pages_flushed: number;
      new_checkpoint_lsn: number;
    }
  | {
      type: "CrashSimulated";
      lost_dirty_pages: number[];
      wal_last_synced_lsn: number;
    }
  | {
      type: "RecoveryStart";
      wal_frames: number;
      last_checkpoint_lsn: number;
    }
  | { type: "RecoveryReplay"; lsn: number; tx_id: number; page_id: number }
  | { type: "RecoveryDiscard"; tx_id: number; reason: string };

export interface RecoveryReport {
  replayed_txs: number[];
  replayed_pages: number;
  discarded_txs: number[];
  truncated_bytes: number;
  corrupt_tail_detected: boolean;
  last_lsn: number;
  last_checkpoint_lsn: number;
}

/** `state` e `diskState` (cópia de `state.disk`). */
export interface ResetResponse {
  state: DbStateSnapshot;
  diskState: DiskSnapshot;
}

export interface ExecuteResponse extends ResetResponse {
  columns: string[];
  rows: SqlValue[][];
  message: string;
  rows_affected: number;
  events: TraceEvent[];
}

export interface CrashResponse extends ResetResponse {
  events: TraceEvent[];
}

export interface RecoverResponse extends ResetResponse {
  report: RecoveryReport;
  events: TraceEvent[];
}

export type PageSource = "ram" | "disk";

export interface ByteRegion {
  start: number;
  end: number;
  kind: "Header" | "Catalog" | "KeysCells" | "FreeSpace" | "Unallocated";
  label: string;
  description: string;
}

export interface PageHexInspection {
  page_id: number;
  source: PageSource;
  size: number;
  page_type: PageType;
  out_of_sync: boolean;
  bytes: number[];
  regions: ByteRegion[];
}

/** JSON aceito por `new GlassDbWasm()` e `reset()`. */
export interface DbConfigInput {
  max_keys_per_node?: number;
  buffer_pool_capacity?: number;
}
