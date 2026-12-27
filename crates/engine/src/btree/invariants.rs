//! Structural verification and read-only inspection of the tree.

use std::collections::BTreeSet;

use super::node::{Node, MAX_INTERNAL_KEYS};
use super::{load, too_deep, MAX_DEPTH};
use crate::buffer_pool::BufferPool;
use crate::error::{GlassError, Result};
use crate::storage::{PageId, StorageBackend};

/// Shape of a valid tree. All zero when it is empty.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TreeStats {
    /// Number of levels; a lone root leaf has depth 1.
    pub depth: u32,
    /// Internal pages in use.
    pub internal_nodes: u32,
    /// Leaf pages in use.
    pub leaf_nodes: u32,
    /// Stored `(key, value)` entries.
    pub entries: u64,
}

/// Decodes one B+Tree page, leaving it unpinned.
pub fn read_node<S: StorageBackend>(pool: &mut BufferPool<S>, page_id: PageId) -> Result<Node> {
    load(pool, page_id)
}

/// Keys allowed in a subtree: `lower <= key < upper`, `None` being unbounded.
#[derive(Clone, Copy)]
struct Bounds {
    lower: Option<i64>,
    upper: Option<i64>,
}

struct Walk {
    max_keys: usize,
    min_internal_keys: usize,
    page_count: u32,
    visited: BTreeSet<PageId>,
    /// `(leaf, its next_leaf)` in key order.
    leaves: Vec<(PageId, PageId)>,
    stats: TreeStats,
}

fn violation(page_id: PageId, what: impl std::fmt::Display) -> GlassError {
    GlassError::CorruptPage(format!("page {page_id}: {what}"))
}

impl Walk {
    fn check_keys(
        &self,
        page_id: PageId,
        keys: impl Iterator<Item = i64>,
        bounds: Bounds,
    ) -> Result<()> {
        let mut previous = None;
        let mut count = 0;
        for key in keys {
            count += 1;
            if previous.is_some_and(|p| p >= key) {
                return Err(violation(page_id, format!("key {key} is out of order")));
            }
            if bounds.lower.is_some_and(|l| key < l) || bounds.upper.is_some_and(|u| key >= u) {
                return Err(violation(
                    page_id,
                    format!(
                        "key {key} is outside the range [{:?}, {:?}) of its separators",
                        bounds.lower, bounds.upper
                    ),
                ));
            }
            previous = Some(key);
        }
        if count > self.max_keys {
            return Err(violation(
                page_id,
                format!("{count} keys exceed the maximum of {}", self.max_keys),
            ));
        }
        Ok(())
    }

    fn visit<S: StorageBackend>(
        &mut self,
        pool: &mut BufferPool<S>,
        page_id: PageId,
        parent: PageId,
        bounds: Bounds,
        depth: u32,
    ) -> Result<()> {
        if depth as usize > MAX_DEPTH {
            return Err(too_deep());
        }
        if page_id == 0 || page_id >= self.page_count {
            return Err(violation(parent, format!("child {page_id} does not exist")));
        }
        if !self.visited.insert(page_id) {
            return Err(violation(page_id, "referenced more than once"));
        }
        // Decoding also rejects a `free_space_offset` beyond the page.
        let node = load(pool, page_id)?;
        let stored_parent = match &node {
            Node::Leaf(leaf) => leaf.parent,
            Node::Internal(internal) => internal.parent,
        };
        if stored_parent != parent {
            return Err(violation(
                page_id,
                format!("parent_page_id is {stored_parent}, expected {parent}"),
            ));
        }
        match node {
            Node::Leaf(leaf) => {
                self.check_keys(page_id, leaf.entries.iter().map(|(k, _)| *k), bounds)?;
                // Large values may leave a leaf below the minimum, never empty.
                if leaf.entries.is_empty() {
                    return Err(violation(page_id, "empty leaf"));
                }
                if self.stats.depth != 0 && self.stats.depth != depth {
                    return Err(violation(
                        page_id,
                        format!("leaf at depth {depth}, others at {}", self.stats.depth),
                    ));
                }
                self.stats.depth = depth;
                self.stats.leaf_nodes += 1;
                self.stats.entries += leaf.entries.len() as u64;
                self.leaves.push((page_id, leaf.next_leaf));
            }
            Node::Internal(internal) => {
                self.check_keys(page_id, internal.keys.iter().copied(), bounds)?;
                let minimum = if parent == 0 {
                    1
                } else {
                    self.min_internal_keys
                };
                if internal.keys.len() < minimum {
                    return Err(violation(
                        page_id,
                        format!("{} keys, minimum is {minimum}", internal.keys.len()),
                    ));
                }
                self.stats.internal_nodes += 1;
                for (index, &child) in internal.children.iter().enumerate() {
                    let child_bounds = Bounds {
                        lower: match index.checked_sub(1) {
                            Some(at) => Some(internal.keys[at]),
                            None => bounds.lower,
                        },
                        upper: internal.keys.get(index).copied().or(bounds.upper),
                    };
                    self.visit(pool, child, page_id, child_bounds, depth + 1)?;
                }
            }
        }
        Ok(())
    }

    /// The `next_leaf` chain must be exactly the leaves in tree order.
    fn check_chain(&self) -> Result<()> {
        let mut successors = self.leaves.iter().map(|(id, _)| *id).skip(1);
        for &(page_id, next_leaf) in &self.leaves {
            let expected = successors.next().unwrap_or(0);
            if next_leaf != expected {
                return Err(violation(
                    page_id,
                    format!("next_leaf_page_id is {next_leaf}, expected {expected}"),
                ));
            }
        }
        Ok(())
    }
}

/// Verifies the whole tree and returns its shape.
pub fn tree_stats<S: StorageBackend>(pool: &mut BufferPool<S>) -> Result<TreeStats> {
    let header = *pool.pager().header();
    if header.root_page_id == 0 {
        return Ok(TreeStats::default());
    }
    let max_keys = header.max_keys_per_node as usize;
    let mut walk = Walk {
        max_keys,
        min_internal_keys: (max_keys.min(MAX_INTERNAL_KEYS) / 2).max(1),
        page_count: header.page_count,
        visited: BTreeSet::new(),
        leaves: Vec::new(),
        stats: TreeStats::default(),
    };
    let bounds = Bounds {
        lower: None,
        upper: None,
    };
    walk.visit(pool, header.root_page_id, 0, bounds, 1)?;
    walk.check_chain()?;
    Ok(walk.stats)
}

/// Checks every structural invariant of the tree.
///
/// Must be called between operations: it fails with
/// [`GlassError::PagePinned`] if any frame is pinned. Violations are reported
/// as [`GlassError::CorruptPage`].
pub fn assert_tree_invariants<S: StorageBackend>(pool: &mut BufferPool<S>) -> Result<()> {
    if let Some(frame) = pool.frames_lru_order().iter().find(|f| f.pin_count > 0) {
        return Err(GlassError::PagePinned(frame.page_id));
    }
    tree_stats(pool).map(drop)
}
