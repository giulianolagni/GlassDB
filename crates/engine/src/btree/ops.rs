//! Search, insert, scan and delete.

use super::node::{
    leaf_entry_size, leaf_size, InternalNode, LeafNode, Node, MAX_INTERNAL_KEYS, MAX_VALUE_LEN,
    NODE_HEADER_SIZE,
};
use super::{
    allocate, load, load_internal, load_leaf, set_parent, store, too_deep, BTree, MAX_DEPTH,
};
use crate::buffer_pool::BufferPool;
use crate::error::{GlassError, Result};
use crate::storage::{PageId, StorageBackend, PAGE_SIZE};
use crate::trace::TraceEvent;

/// Internal nodes walked from the root: `(page, index of the child taken)`.
type Path = Vec<(PageId, usize)>;

#[derive(Debug, Clone, Copy)]
struct Limits {
    max_keys: usize,
    min_keys: usize,
}

fn limits<S: StorageBackend>(pool: &BufferPool<S>) -> Limits {
    let max_keys = (pool.pager().header().max_keys_per_node as usize).min(MAX_INTERNAL_KEYS);
    Limits {
        max_keys,
        min_keys: (max_keys / 2).max(1),
    }
}

const LEAF: &str = "LEAF";
const INTERNAL: &str = "INTERNAL";

fn visit_leaf<S: StorageBackend>(
    pool: &BufferPool<S>,
    page_id: PageId,
    leaf: &LeafNode,
    depth: usize,
) {
    pool.trace().record_with(|| TraceEvent::NodeVisit {
        page_id,
        node_type: LEAF.to_owned(),
        keys: leaf.entries.iter().map(|(key, _)| *key).collect(),
        depth,
    });
}

/// Descends to the leaf responsible for `key`; `None` if the tree is empty.
fn find_leaf<S: StorageBackend>(
    pool: &mut BufferPool<S>,
    key: i64,
) -> Result<Option<(Path, PageId, LeafNode)>> {
    let mut page_id = pool.pager().header().root_page_id;
    if page_id == 0 {
        return Ok(None);
    }
    let mut path = Path::new();
    loop {
        match load(pool, page_id)? {
            Node::Leaf(leaf) => {
                visit_leaf(pool, page_id, &leaf, path.len());
                return Ok(Some((path, page_id, leaf)));
            }
            Node::Internal(node) => {
                pool.trace().record_with(|| TraceEvent::NodeVisit {
                    page_id,
                    node_type: INTERNAL.to_owned(),
                    keys: node.keys.clone(),
                    depth: path.len(),
                });
                if path.len() >= MAX_DEPTH {
                    return Err(too_deep());
                }
                let index = node.child_index(key);
                path.push((page_id, index));
                page_id = node.children[index];
            }
        }
    }
}

fn leaf_fits(entries: &[(i64, Vec<u8>)], max_keys: usize) -> bool {
    entries.len() <= max_keys && leaf_size(entries) <= PAGE_SIZE
}

/// Where to cut an overflowing leaf. Normally one cut, as close to the middle
/// as both limits allow. A large value in the middle of other large ones may
/// need two cuts (three leaves): no two-way split fits it.
fn split_points(entries: &[(i64, Vec<u8>)], max_keys: usize) -> Vec<usize> {
    let middle = entries.len() / 2;
    let two_way = (1..entries.len())
        .filter(|&at| leaf_fits(&entries[..at], max_keys) && leaf_fits(&entries[at..], max_keys))
        .min_by_key(|&at| at.abs_diff(middle));
    if let Some(at) = two_way {
        return vec![at];
    }
    // Greedy packing: every single entry fits, so each piece is non-empty.
    let mut points = Vec::new();
    let mut start = 0;
    for end in 1..=entries.len() {
        if !leaf_fits(&entries[start..end], max_keys) {
            start = end - 1;
            points.push(start);
        }
    }
    points
}

/// Splits an overflowing leaf and links the new leaves into the chain.
fn split_leaf<S: StorageBackend>(
    pool: &mut BufferPool<S>,
    path: Path,
    leaf_id: PageId,
    mut leaf: LeafNode,
    limits: Limits,
) -> Result<()> {
    let mut pieces = Vec::new();
    for at in split_points(&leaf.entries, limits.max_keys)
        .into_iter()
        .rev()
    {
        pieces.push(leaf.entries.split_off(at));
    }
    pieces.reverse();

    let mut new_ids = Vec::new();
    for _ in &pieces {
        new_ids.push(allocate(pool)?);
    }

    // Right to left, so that each leaf knows its successor.
    let mut next_leaf = leaf.next_leaf;
    let mut separators = Vec::new();
    for (entries, page_id) in pieces.into_iter().zip(new_ids).rev() {
        let right = LeafNode {
            parent: leaf.parent,
            next_leaf,
            entries,
        };
        store(pool, page_id, &right.encode()?)?;
        let first_key = right.entries.first().map(|(key, _)| *key).ok_or_else(|| {
            GlassError::CorruptPage(format!("split of leaf {leaf_id} produced an empty page"))
        })?;
        separators.push((first_key, page_id));
        next_leaf = page_id;
    }
    separators.reverse();
    leaf.next_leaf = next_leaf;
    store(pool, leaf_id, &leaf.encode()?)?;
    for &(promoted_key, new_page_id) in &separators {
        pool.trace().record_with(|| TraceEvent::NodeSplit {
            page_id: leaf_id,
            new_page_id,
            promoted_key,
            node_type: LEAF.to_owned(),
        });
    }

    insert_into_parent(pool, path, leaf_id, separators, limits)
}

/// Adds `(separator, right page)` pairs after `left_id` in its parent,
/// splitting upwards while nodes overflow and growing a new root if needed.
fn insert_into_parent<S: StorageBackend>(
    pool: &mut BufferPool<S>,
    mut path: Path,
    mut left_id: PageId,
    mut separators: Vec<(i64, PageId)>,
    limits: Limits,
) -> Result<()> {
    while let Some((parent_id, index)) = path.pop() {
        let mut parent = load_internal(pool, parent_id)?;
        for (offset, &(key, child)) in separators.iter().enumerate() {
            parent.keys.insert(index + offset, key);
            parent.children.insert(index + offset + 1, child);
        }
        if parent.keys.len() <= limits.max_keys {
            return store(pool, parent_id, &parent.encode()?);
        }

        // The middle key moves up and stays in neither half.
        let middle = parent.keys.len() / 2;
        let right = InternalNode {
            parent: parent.parent,
            keys: parent.keys.split_off(middle + 1),
            children: parent.children.split_off(middle + 1),
        };
        let promoted = parent.keys.pop().ok_or_else(|| {
            GlassError::CorruptPage(format!("internal node {parent_id} is too small to split"))
        })?;
        let right_id = allocate(pool)?;
        store(pool, right_id, &right.encode()?)?;
        store(pool, parent_id, &parent.encode()?)?;
        for &child in &right.children {
            set_parent(pool, child, right_id)?;
        }
        pool.trace().record_with(|| TraceEvent::NodeSplit {
            page_id: parent_id,
            new_page_id: right_id,
            promoted_key: promoted,
            node_type: INTERNAL.to_owned(),
        });
        left_id = parent_id;
        separators = vec![(promoted, right_id)];
    }

    let root_id = allocate(pool)?;
    let mut root = InternalNode {
        parent: 0,
        keys: Vec::new(),
        children: vec![left_id],
    };
    for (key, child) in separators {
        root.keys.push(key);
        root.children.push(child);
    }
    store(pool, root_id, &root.encode()?)?;
    for &child in &root.children {
        set_parent(pool, child, root_id)?;
    }
    pool.pager_mut().set_root_page_id(root_id)
}

/// Moves `right` into `left`, drops it from the parent and frees its page.
/// `separator` is the index of the parent key between the two.
fn merge_leaves<S: StorageBackend>(
    pool: &mut BufferPool<S>,
    (parent_id, parent): (PageId, &mut InternalNode),
    separator: usize,
    (left_id, mut left): (PageId, LeafNode),
    (right_id, right): (PageId, LeafNode),
) -> Result<()> {
    left.entries.extend(right.entries);
    left.next_leaf = right.next_leaf;
    store(pool, left_id, &left.encode()?)?;
    parent.keys.remove(separator);
    parent.children.remove(separator + 1);
    store(pool, parent_id, &parent.encode()?)?;
    pool.free_page(right_id)?;
    pool.trace().record_with(|| TraceEvent::NodeMerge {
        left_page_id: left_id,
        right_page_id: right_id,
        node_type: LEAF.to_owned(),
    });
    Ok(())
}

/// Internal counterpart of [`merge_leaves`]: the separator comes down.
fn merge_internals<S: StorageBackend>(
    pool: &mut BufferPool<S>,
    (parent_id, parent): (PageId, &mut InternalNode),
    separator: usize,
    (left_id, mut left): (PageId, InternalNode),
    (right_id, right): (PageId, InternalNode),
) -> Result<()> {
    left.keys.push(parent.keys.remove(separator));
    left.keys.extend(right.keys);
    for &child in &right.children {
        set_parent(pool, child, left_id)?;
    }
    left.children.extend(right.children);
    store(pool, left_id, &left.encode()?)?;
    parent.children.remove(separator + 1);
    store(pool, parent_id, &parent.encode()?)?;
    pool.free_page(right_id)?;
    pool.trace().record_with(|| TraceEvent::NodeMerge {
        left_page_id: left_id,
        right_page_id: right_id,
        node_type: INTERNAL.to_owned(),
    });
    Ok(())
}

/// Fixes an underfull leaf that is child `index` of `parent_id`. Returns
/// whether it merged, which leaves the parent with one key less.
fn rebalance_leaf<S: StorageBackend>(
    pool: &mut BufferPool<S>,
    parent_id: PageId,
    index: usize,
    (leaf_id, mut leaf): (PageId, LeafNode),
    limits: Limits,
) -> Result<bool> {
    let mut parent = load_internal(pool, parent_id)?;
    let mut left = match index.checked_sub(1) {
        Some(at) => Some((parent.children[at], load_leaf(pool, parent.children[at])?)),
        None => None,
    };
    let mut right = match parent.children.get(index + 1) {
        Some(&id) => Some((id, load_leaf(pool, id)?)),
        None => None,
    };
    let free = PAGE_SIZE.saturating_sub(leaf.serialized_size());
    let has_room = |value: &[u8]| leaf_entry_size(value.len()) <= free;

    if let Some((left_id, left)) = left.as_mut() {
        let can_lend = left.entries.len() > limits.min_keys
            && left.entries.last().is_some_and(|(_, v)| has_room(v));
        if let Some(entry) = can_lend.then(|| left.entries.pop()).flatten() {
            parent.keys[index - 1] = entry.0;
            leaf.entries.insert(0, entry);
            store(pool, *left_id, &left.encode()?)?;
            store(pool, leaf_id, &leaf.encode()?)?;
            store(pool, parent_id, &parent.encode()?)?;
            return Ok(false);
        }
    }
    if let Some((right_id, right)) = right.as_mut() {
        let can_lend = right.entries.len() > limits.min_keys
            && right.entries.first().is_some_and(|(_, v)| has_room(v));
        if can_lend {
            leaf.entries.push(right.entries.remove(0));
            if let Some(&(first_key, _)) = right.entries.first() {
                parent.keys[index] = first_key;
            }
            store(pool, leaf_id, &leaf.encode()?)?;
            store(pool, *right_id, &right.encode()?)?;
            store(pool, parent_id, &parent.encode()?)?;
            return Ok(false);
        }
    }

    let fits = |a: &LeafNode, b: &LeafNode| {
        a.entries.len() + b.entries.len() <= limits.max_keys
            && a.serialized_size() + b.serialized_size() - NODE_HEADER_SIZE <= PAGE_SIZE
    };
    if let Some(left) = left.filter(|(_, left)| fits(left, &leaf)) {
        let parent = (parent_id, &mut parent);
        merge_leaves(pool, parent, index - 1, left, (leaf_id, leaf))?;
        return Ok(true);
    }
    if let Some(right) = right.filter(|(_, right)| fits(&leaf, right)) {
        let parent = (parent_id, &mut parent);
        merge_leaves(pool, parent, index, (leaf_id, leaf), right)?;
        return Ok(true);
    }
    // Large values: underfull but non-empty, see the module documentation.
    Ok(false)
}

/// Internal counterpart of [`rebalance_leaf`]: keys rotate through the parent.
fn rebalance_internal<S: StorageBackend>(
    pool: &mut BufferPool<S>,
    parent_id: PageId,
    index: usize,
    (node_id, mut node): (PageId, InternalNode),
    limits: Limits,
) -> Result<bool> {
    let mut parent = load_internal(pool, parent_id)?;
    let mut left = match index.checked_sub(1) {
        Some(at) => Some((
            parent.children[at],
            load_internal(pool, parent.children[at])?,
        )),
        None => None,
    };
    let mut right = match parent.children.get(index + 1) {
        Some(&id) => Some((id, load_internal(pool, id)?)),
        None => None,
    };

    if let Some((left_id, left)) = left.as_mut() {
        if left.keys.len() > limits.min_keys {
            if let (Some(key), Some(child)) = (left.keys.pop(), left.children.pop()) {
                node.keys.insert(0, parent.keys[index - 1]);
                node.children.insert(0, child);
                parent.keys[index - 1] = key;
                store(pool, *left_id, &left.encode()?)?;
                store(pool, node_id, &node.encode()?)?;
                store(pool, parent_id, &parent.encode()?)?;
                set_parent(pool, child, node_id)?;
                return Ok(false);
            }
        }
    }
    if let Some((right_id, right)) = right.as_mut() {
        if right.keys.len() > limits.min_keys {
            let child = right.children.remove(0);
            node.keys.push(parent.keys[index]);
            node.children.push(child);
            parent.keys[index] = right.keys.remove(0);
            store(pool, node_id, &node.encode()?)?;
            store(pool, *right_id, &right.encode()?)?;
            store(pool, parent_id, &parent.encode()?)?;
            set_parent(pool, child, node_id)?;
            return Ok(false);
        }
    }

    let fits =
        |a: &InternalNode, b: &InternalNode| a.keys.len() + 1 + b.keys.len() <= limits.max_keys;
    if let Some(left) = left.filter(|(_, left)| fits(left, &node)) {
        let parent = (parent_id, &mut parent);
        merge_internals(pool, parent, index - 1, left, (node_id, node))?;
        return Ok(true);
    }
    if let Some(right) = right.filter(|(_, right)| fits(&node, right)) {
        let parent = (parent_id, &mut parent);
        merge_internals(pool, parent, index, (node_id, node), right)?;
        return Ok(true);
    }
    Err(GlassError::CorruptPage(format!(
        "internal node {node_id} is underfull and has no sibling to merge with"
    )))
}

/// Removes a root that no longer holds anything of its own.
fn shrink_root<S: StorageBackend>(pool: &mut BufferPool<S>, root_id: PageId) -> Result<()> {
    let new_root = match load(pool, root_id)? {
        Node::Leaf(leaf) if leaf.entries.is_empty() => 0,
        Node::Internal(node) if node.keys.is_empty() => {
            let child = node.children[0];
            set_parent(pool, child, 0)?;
            child
        }
        _ => return Ok(()),
    };
    pool.pager_mut().set_root_page_id(new_root)?;
    pool.free_page(root_id)
}

/// Restores the minimum occupancy from `page_id` up to the root.
fn rebalance<S: StorageBackend>(
    pool: &mut BufferPool<S>,
    mut path: Path,
    mut page_id: PageId,
) -> Result<()> {
    let limits = limits(pool);
    while let Some((parent_id, index)) = path.pop() {
        let merged = match load(pool, page_id)? {
            Node::Leaf(leaf) if leaf.entries.len() < limits.min_keys => {
                rebalance_leaf(pool, parent_id, index, (page_id, leaf), limits)?
            }
            Node::Internal(node) if node.keys.len() < limits.min_keys => {
                rebalance_internal(pool, parent_id, index, (page_id, node), limits)?
            }
            _ => false,
        };
        if !merged {
            return Ok(());
        }
        page_id = parent_id;
    }
    shrink_root(pool, page_id)
}

impl BTree {
    /// Returns the value stored under `key`.
    pub fn get<S: StorageBackend>(pool: &mut BufferPool<S>, key: i64) -> Result<Option<Vec<u8>>> {
        let Some((_, _, mut leaf)) = find_leaf(pool, key)? else {
            return Ok(None);
        };
        Ok(leaf
            .search(key)
            .ok()
            .map(|index| leaf.entries.swap_remove(index).1))
    }

    /// Inserts or replaces, returning the previous value.
    ///
    /// Fails with [`GlassError::EntryTooLarge`], before touching anything, if
    /// the value is longer than [`MAX_VALUE_LEN`].
    pub fn insert<S: StorageBackend>(
        pool: &mut BufferPool<S>,
        key: i64,
        value: Vec<u8>,
    ) -> Result<Option<Vec<u8>>> {
        if value.len() > MAX_VALUE_LEN {
            return Err(GlassError::EntryTooLarge {
                len: value.len(),
                max: MAX_VALUE_LEN,
            });
        }
        let Some((path, leaf_id, mut leaf)) = find_leaf(pool, key)? else {
            let root_id = allocate(pool)?;
            let root = LeafNode {
                entries: vec![(key, value)],
                ..LeafNode::default()
            };
            store(pool, root_id, &root.encode()?)?;
            pool.pager_mut().set_root_page_id(root_id)?;
            return Ok(None);
        };

        let previous = match leaf.search(key) {
            Ok(index) => Some(std::mem::replace(&mut leaf.entries[index].1, value)),
            Err(index) => {
                leaf.entries.insert(index, (key, value));
                None
            }
        };
        let limits = limits(pool);
        if leaf_fits(&leaf.entries, limits.max_keys) {
            store(pool, leaf_id, &leaf.encode()?)?;
        } else {
            split_leaf(pool, path, leaf_id, leaf, limits)?;
        }
        Ok(previous)
    }

    /// Entries with `start <= key <= end`, in key order.
    pub fn range_scan<S: StorageBackend>(
        pool: &mut BufferPool<S>,
        start: i64,
        end: i64,
    ) -> Result<Vec<(i64, Vec<u8>)>> {
        let mut found = Vec::new();
        if start > end {
            return Ok(found);
        }
        let Some((path, _, mut leaf)) = find_leaf(pool, start)? else {
            return Ok(found);
        };
        // A chain cannot visit more leaves than there are pages.
        for _ in 0..pool.pager().header().page_count {
            let next_leaf = leaf.next_leaf;
            for (key, value) in leaf.entries {
                if key > end {
                    return Ok(found);
                }
                if key >= start {
                    found.push((key, value));
                }
            }
            if next_leaf == 0 {
                return Ok(found);
            }
            leaf = load_leaf(pool, next_leaf)?;
            visit_leaf(pool, next_leaf, &leaf, path.len());
        }
        Err(GlassError::CorruptPage(
            "leaf chain contains a cycle".to_owned(),
        ))
    }

    /// Every entry, in key order.
    pub fn scan_all<S: StorageBackend>(pool: &mut BufferPool<S>) -> Result<Vec<(i64, Vec<u8>)>> {
        // Descending to `i64::MIN` reaches the leftmost leaf.
        Self::range_scan(pool, i64::MIN, i64::MAX)
    }

    /// Removes `key`, returning its value, and rebalances the tree.
    pub fn delete<S: StorageBackend>(
        pool: &mut BufferPool<S>,
        key: i64,
    ) -> Result<Option<Vec<u8>>> {
        let Some((path, leaf_id, mut leaf)) = find_leaf(pool, key)? else {
            return Ok(None);
        };
        let Ok(index) = leaf.search(key) else {
            return Ok(None);
        };
        let (_, previous) = leaf.entries.remove(index);
        store(pool, leaf_id, &leaf.encode()?)?;
        rebalance(pool, path, leaf_id)?;
        Ok(Some(previous))
    }
}
