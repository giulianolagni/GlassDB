//! Disk B+Tree over the [`BufferPool`].
//!
//! Keys are `i64`, values are byte strings of up to [`MAX_VALUE_LEN`] bytes.
//! The root lives in the database header and `max_keys_per_node` is read from
//! it, capped at [`MAX_INTERNAL_KEYS`]. Nodes are also limited to 4096 bytes.
//!
//! # Pinning
//! Pages are decoded into owned nodes and unpinned at once, so an operation
//! never holds more than one pin, works with a single-frame pool and leaves
//! nothing pinned when it fails.
//!
//! # Underfull leaves
//! The minimum occupancy is `max_keys_per_node / 2` keys (at least 1), after
//! the cap above. A non-root leaf may legitimately hold fewer:
//!
//! * a split forced by the byte limit can create such a leaf on insert. With
//!   large `max_keys_per_node` (the native default) this is the usual state of
//!   leaves whose values are not tiny;
//! * a delete from an underfull leaf borrows at most one entry, which may not
//!   be enough to reach the minimum;
//! * a delete can find that neither borrowing nor merging fits in 4096 bytes,
//!   and then keeps the leaf as it is.
//!
//! A non-root leaf is never empty, and non-root internal nodes always respect
//! the minimum (the root may hold a single key).
//!
//! # Atomicity
//! A split or merge touches several pages, so calling these operations on a
//! bare pool is not atomic. [`Database`](crate::Database) runs them on a
//! private overlay and makes the result durable through the WAL.

mod invariants;
mod node;
mod ops;
#[cfg(test)]
mod tests;

pub use invariants::{assert_tree_invariants, read_node, tree_stats, TreeStats};
pub use node::{InternalNode, LeafNode, Node, MAX_INTERNAL_KEYS, MAX_VALUE_LEN, NODE_HEADER_SIZE};

use crate::buffer_pool::BufferPool;
use crate::error::{GlassError, Result};
use crate::storage::{PageData, PageId, StorageBackend};

/// Deeper than any valid tree can be (every internal node has two or more
/// children and page ids are `u32`); reaching it means the pages form a cycle.
const MAX_DEPTH: usize = 64;

/// The B+Tree operations. The tree has no state of its own: everything is in
/// the pages and the database header.
#[derive(Debug, Clone, Copy)]
pub struct BTree;

fn too_deep() -> GlassError {
    GlassError::CorruptPage(format!("tree is deeper than {MAX_DEPTH} levels"))
}

/// Decodes a page, releasing the pin before reporting any decode error.
fn load<S: StorageBackend>(pool: &mut BufferPool<S>, page_id: PageId) -> Result<Node> {
    let node = Node::decode(pool.fetch_page(page_id)?);
    pool.unpin_page(page_id, false)?;
    node
}

fn load_leaf<S: StorageBackend>(pool: &mut BufferPool<S>, page_id: PageId) -> Result<LeafNode> {
    match load(pool, page_id)? {
        Node::Leaf(leaf) => Ok(leaf),
        Node::Internal(_) => Err(GlassError::CorruptPage(format!(
            "page {page_id} should be a leaf"
        ))),
    }
}

fn load_internal<S: StorageBackend>(
    pool: &mut BufferPool<S>,
    page_id: PageId,
) -> Result<InternalNode> {
    match load(pool, page_id)? {
        Node::Internal(node) => Ok(node),
        Node::Leaf(_) => Err(GlassError::CorruptPage(format!(
            "page {page_id} should be an internal node"
        ))),
    }
}

/// Replaces a page's content with an already encoded node.
fn store<S: StorageBackend>(
    pool: &mut BufferPool<S>,
    page_id: PageId,
    data: &PageData,
) -> Result<()> {
    pool.fetch_page_mut(page_id)?.copy_from_slice(data);
    pool.unpin_page(page_id, true)
}

/// Allocates an unpinned page. The caller must [`store`] a node into it.
fn allocate<S: StorageBackend>(pool: &mut BufferPool<S>) -> Result<PageId> {
    let (page_id, _) = pool.new_page()?;
    pool.unpin_page(page_id, true)?;
    Ok(page_id)
}

/// Patches only the parent pointer, so the rest of the child stays untouched.
fn set_parent<S: StorageBackend>(
    pool: &mut BufferPool<S>,
    child: PageId,
    parent: PageId,
) -> Result<()> {
    let page = pool.fetch_page_mut(child)?;
    page[node::PARENT_OFFSET..node::PARENT_OFFSET + 4].copy_from_slice(&parent.to_le_bytes());
    pool.unpin_page(child, true)
}
