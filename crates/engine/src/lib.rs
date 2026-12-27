//! GlassDB storage engine.
//!
//! This crate is platform independent and must keep compiling for
//! `wasm32-unknown-unknown`. All I/O goes through [`StorageBackend`].

pub mod btree;
pub mod buffer_pool;
pub mod config;
pub mod error;
pub mod pager;
pub mod storage;

pub use btree::{
    assert_tree_invariants, read_node, tree_stats, BTree, InternalNode, LeafNode, Node, TreeStats,
    MAX_INTERNAL_KEYS, MAX_VALUE_LEN, NODE_HEADER_SIZE,
};
pub use buffer_pool::{BufferPool, BufferPoolMetrics, FrameInfo};
pub use config::DbConfig;
pub use error::{GlassError, Result};
pub use pager::{
    DatabaseHeader, Pager, FORMAT_VERSION, MAGIC, PAGE_TYPE_FREE, PAGE_TYPE_INTERNAL,
    PAGE_TYPE_LEAF,
};
#[cfg(not(target_arch = "wasm32"))]
pub use storage::FileBackend;
pub use storage::{MemoryBackend, PageData, PageId, StorageBackend, PAGE_SIZE};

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
