//! GlassDB storage engine.
//!
//! This crate is platform independent and must keep compiling for
//! `wasm32-unknown-unknown`. All I/O goes through [`StorageBackend`] and
//! [`WalBackend`]. [`Database`] is the transactional entry point.

pub mod btree;
pub mod buffer_pool;
pub mod catalog;
pub mod config;
pub mod db;
pub mod error;
pub mod inspect;
mod overlay;
pub mod pager;
pub mod sql;
pub mod storage;
pub mod trace;
pub mod wal;

pub use btree::{
    assert_tree_invariants, read_node, tree_stats, BTree, InternalNode, LeafNode, Node, TreeStats,
    MAX_INTERNAL_KEYS, MAX_VALUE_LEN, NODE_HEADER_SIZE,
};
pub use buffer_pool::{BufferPool, BufferPoolMetrics, FrameInfo};
pub use catalog::{ColumnDef, ColumnType, SqlValue, TableSchema, Value};
pub use config::DbConfig;
pub use db::Database;
pub use error::{GlassError, Result};
pub use inspect::{
    BufferPoolSnapshot, ByteRegion, DbStateSnapshot, DiskPageSnapshot, DiskSnapshot, FrameSnapshot,
    HeaderSnapshot, LeafEntryPreview, PageHexInspection, PageSource, TreeNodeSnapshot,
    TreeSnapshot, WalSnapshot,
};
pub use pager::{
    DatabaseHeader, Pager, FORMAT_VERSION, MAGIC, PAGE_TYPE_FREE, PAGE_TYPE_INTERNAL,
    PAGE_TYPE_LEAF,
};
pub use sql::{Position, QueryResult};
#[cfg(not(target_arch = "wasm32"))]
pub use storage::FileBackend;
pub use storage::{MemoryBackend, PageData, PageId, StorageBackend, PAGE_SIZE};
pub use trace::{TraceCollector, TraceEvent};
#[cfg(not(target_arch = "wasm32"))]
pub use wal::FileWalBackend;
pub use wal::{
    FaultInjector, FaultPoint, FrameError, MemoryWalBackend, RecoveryReport, TailDamage,
    WalBackend, WalEntrySummary, WalFrame, WalManager, WalRecordType, WalScan,
};

/// Returns the version of the engine, as declared in its Cargo manifest.
pub fn engine_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Liveness check used by the frontends to confirm the engine is reachable.
pub fn ping() -> &'static str {
    "pong"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_version_matches_release() {
        assert_eq!(engine_version(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn ping_answers_pong() {
        assert_eq!(ping(), "pong");
    }
}
