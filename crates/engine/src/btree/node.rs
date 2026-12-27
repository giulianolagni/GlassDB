//! Binary layout of B+Tree nodes (one node per 4096-byte page, little-endian).
//!
//! ```text
//! [0]       page_type          u8   (1 = internal, 2 = leaf)
//! [1]       flags              u8   (0)
//! [2..4]    num_keys           u16
//! [4..8]    parent_page_id     u32  (0 = root)
//! [8..12]   next_leaf_page_id  u32  (leaves only, 0 = last)
//! [12..16]  free_space_offset  u32  (end of the serialized content)
//! [16..]    body, then zeros up to 4096
//!
//! internal body: c0 u32, (k0 i64, c1 u32), ..., (k[n-1] i64, c[n] u32)
//! leaf body:     (key i64, value_len u32, value) * num_keys
//! ```

use crate::error::{GlassError, Result};
use crate::pager::{PAGE_TYPE_INTERNAL, PAGE_TYPE_LEAF};
use crate::storage::{PageData, PageId, PAGE_SIZE};

/// Size of the header shared by every B+Tree page.
pub const NODE_HEADER_SIZE: usize = 16;

pub(super) const PARENT_OFFSET: usize = 4;
const CHILD_SIZE: usize = 4;
const INTERNAL_ENTRY_SIZE: usize = 8 + CHILD_SIZE;
const LEAF_ENTRY_OVERHEAD: usize = 8 + 4;

/// Largest value a leaf can hold: one entry alone in an otherwise empty page.
pub const MAX_VALUE_LEN: usize = PAGE_SIZE - NODE_HEADER_SIZE - LEAF_ENTRY_OVERHEAD;

/// Largest number of keys that physically fits in an internal node.
pub const MAX_INTERNAL_KEYS: usize =
    (PAGE_SIZE - NODE_HEADER_SIZE - CHILD_SIZE) / INTERNAL_ENTRY_SIZE;

/// Bytes one `(key, value)` entry occupies in a leaf.
pub(super) fn leaf_entry_size(value_len: usize) -> usize {
    LEAF_ENTRY_OVERHEAD + value_len
}

/// Bytes a leaf holding `entries` occupies, header included.
pub(super) fn leaf_size(entries: &[(i64, Vec<u8>)]) -> usize {
    NODE_HEADER_SIZE
        + entries
            .iter()
            .map(|(_, value)| leaf_entry_size(value.len()))
            .sum::<usize>()
}

/// A decoded leaf node.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeafNode {
    /// Parent page, `0` for the root.
    pub parent: PageId,
    /// Right sibling in key order, `0` for the last leaf.
    pub next_leaf: PageId,
    /// Entries in strictly increasing key order.
    pub entries: Vec<(i64, Vec<u8>)>,
}

/// A decoded internal node with `keys.len() + 1` children.
///
/// Keys below `keys[0]` live under `children[0]`; keys in
/// `[keys[i - 1], keys[i])` under `children[i]`; keys from the last one up
/// under the last child.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InternalNode {
    /// Parent page, `0` for the root.
    pub parent: PageId,
    /// Separators in strictly increasing order.
    pub keys: Vec<i64>,
    /// Child pages.
    pub children: Vec<PageId>,
}

/// A decoded B+Tree page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    /// Internal (routing) node.
    Internal(InternalNode),
    /// Leaf (data) node.
    Leaf(LeafNode),
}

struct Header {
    page_type: u8,
    num_keys: usize,
    parent: PageId,
    next_leaf: PageId,
    free_space_offset: usize,
}

/// Sequential writer. Callers check the total size before writing.
struct Writer {
    page: PageData,
    offset: usize,
}

impl Writer {
    /// Starts a page of `size` serialized bytes, header already filled in.
    fn new(
        page_type: u8,
        num_keys: usize,
        parent: PageId,
        next_leaf: PageId,
        size: usize,
    ) -> Result<Self> {
        if size > PAGE_SIZE {
            return Err(GlassError::NodeOverflow { size });
        }
        let mut writer = Self {
            page: [0; PAGE_SIZE],
            offset: 0,
        };
        // Both fit: a node of at most 4096 bytes has a few hundred keys.
        writer.put(&[page_type, 0]);
        writer.put(&(num_keys as u16).to_le_bytes());
        writer.put(&parent.to_le_bytes());
        writer.put(&next_leaf.to_le_bytes());
        writer.put(&(size as u32).to_le_bytes());
        Ok(writer)
    }

    fn put(&mut self, bytes: &[u8]) {
        let end = self.offset + bytes.len();
        self.page[self.offset..end].copy_from_slice(bytes);
        self.offset = end;
    }
}

/// Bounds-checked sequential reader: corrupt lengths become errors.
struct Reader<'a> {
    page: &'a PageData,
    offset: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let bytes = self
            .offset
            .checked_add(len)
            .and_then(|end| self.page.get(self.offset..end))
            .ok_or_else(|| {
                GlassError::CorruptPage(format!(
                    "node content runs past the page end at offset {}",
                    self.offset
                ))
            })?;
        self.offset += len;
        Ok(bytes)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut array = [0; N];
        array.copy_from_slice(self.take(N)?);
        Ok(array)
    }

    fn u16(&mut self) -> Result<u16> {
        self.array().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Result<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn i64(&mut self) -> Result<i64> {
        self.array().map(i64::from_le_bytes)
    }

    fn header(&mut self) -> Result<Header> {
        let [page_type, _flags] = self.array()?;
        Ok(Header {
            page_type,
            num_keys: usize::from(self.u16()?),
            parent: self.u32()?,
            next_leaf: self.u32()?,
            free_space_offset: self.u32()? as usize,
        })
    }
}

impl LeafNode {
    /// Exact number of bytes this node serializes to.
    pub fn serialized_size(&self) -> usize {
        leaf_size(&self.entries)
    }

    /// Position of `key`, or where it would be inserted.
    pub(super) fn search(&self, key: i64) -> std::result::Result<usize, usize> {
        self.entries.binary_search_by_key(&key, |(k, _)| *k)
    }

    /// Serializes into a page whose free space is zeroed.
    pub fn encode(&self) -> Result<PageData> {
        let mut writer = Writer::new(
            PAGE_TYPE_LEAF,
            self.entries.len(),
            self.parent,
            self.next_leaf,
            self.serialized_size(),
        )?;
        for (key, value) in &self.entries {
            writer.put(&key.to_le_bytes());
            writer.put(&(value.len() as u32).to_le_bytes());
            writer.put(value);
        }
        Ok(writer.page)
    }
}

impl InternalNode {
    /// Exact number of bytes this node serializes to.
    pub fn serialized_size(&self) -> usize {
        NODE_HEADER_SIZE + CHILD_SIZE + self.keys.len() * INTERNAL_ENTRY_SIZE
    }

    /// Index of the child whose key range contains `key`.
    pub(super) fn child_index(&self, key: i64) -> usize {
        self.keys.partition_point(|&separator| separator <= key)
    }

    /// Serializes into a page whose free space is zeroed.
    pub fn encode(&self) -> Result<PageData> {
        if self.children.len() != self.keys.len() + 1 {
            return Err(GlassError::CorruptPage(format!(
                "internal node has {} keys but {} children",
                self.keys.len(),
                self.children.len()
            )));
        }
        let mut writer = Writer::new(
            PAGE_TYPE_INTERNAL,
            self.keys.len(),
            self.parent,
            0,
            self.serialized_size(),
        )?;
        let mut children = self.children.iter();
        if let Some(first) = children.next() {
            writer.put(&first.to_le_bytes());
        }
        for (key, child) in self.keys.iter().zip(children) {
            writer.put(&key.to_le_bytes());
            writer.put(&child.to_le_bytes());
        }
        Ok(writer.page)
    }
}

impl Node {
    /// Parses a B+Tree page. Rejects other page types, content that overruns
    /// the page and a `free_space_offset` that disagrees with the content.
    pub fn decode(page: &PageData) -> Result<Self> {
        let mut reader = Reader { page, offset: 0 };
        let header = reader.header()?;
        let node = match header.page_type {
            PAGE_TYPE_LEAF => {
                let mut entries = Vec::new();
                for _ in 0..header.num_keys {
                    let key = reader.i64()?;
                    let len = reader.u32()? as usize;
                    entries.push((key, reader.take(len)?.to_vec()));
                }
                Self::Leaf(LeafNode {
                    parent: header.parent,
                    next_leaf: header.next_leaf,
                    entries,
                })
            }
            PAGE_TYPE_INTERNAL => {
                let mut keys = Vec::new();
                let mut children = vec![reader.u32()?];
                for _ in 0..header.num_keys {
                    keys.push(reader.i64()?);
                    children.push(reader.u32()?);
                }
                Self::Internal(InternalNode {
                    parent: header.parent,
                    keys,
                    children,
                })
            }
            other => {
                return Err(GlassError::CorruptPage(format!(
                    "page type {other} is not a B+Tree node"
                )))
            }
        };
        if header.free_space_offset != reader.offset {
            return Err(GlassError::CorruptPage(format!(
                "free_space_offset is {} but the content ends at {}",
                header.free_space_offset, reader.offset
            )));
        }
        Ok(node)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacities_follow_from_the_page_size() {
        assert_eq!(MAX_VALUE_LEN, 4068);
        assert_eq!(MAX_INTERNAL_KEYS, 339);
    }

    #[test]
    fn leaf_has_exact_layout_and_round_trips() {
        let leaf = LeafNode {
            parent: 7,
            next_leaf: 9,
            entries: vec![(-2, b"ab".to_vec()), (5, Vec::new())],
        };
        let page = leaf.encode().unwrap();
        assert_eq!(page[0..4], [PAGE_TYPE_LEAF, 0, 2, 0]);
        assert_eq!(page[4..8], [7, 0, 0, 0]);
        assert_eq!(page[8..12], [9, 0, 0, 0]);
        // 16 + (8 + 4 + 2) + (8 + 4 + 0)
        assert_eq!(page[12..16], [42, 0, 0, 0]);
        assert_eq!(page[16..24], (-2i64).to_le_bytes());
        assert_eq!(page[24..28], [2, 0, 0, 0]);
        assert_eq!(&page[28..30], b"ab");
        assert_eq!(page[30..38], 5i64.to_le_bytes());
        assert_eq!(page[38..42], [0; 4]);
        assert!(page[42..].iter().all(|&b| b == 0));
        assert_eq!(leaf.serialized_size(), 42);
        assert_eq!(Node::decode(&page).unwrap(), Node::Leaf(leaf));
    }

    #[test]
    fn internal_has_exact_layout_and_round_trips() {
        let node = InternalNode {
            parent: 3,
            keys: vec![10, 20],
            children: vec![4, 5, 6],
        };
        let page = node.encode().unwrap();
        assert_eq!(page[0..4], [PAGE_TYPE_INTERNAL, 0, 2, 0]);
        assert_eq!(page[4..8], [3, 0, 0, 0]);
        assert_eq!(page[8..12], [0; 4]);
        assert_eq!(page[12..16], [44, 0, 0, 0]);
        assert_eq!(page[16..20], [4, 0, 0, 0]);
        assert_eq!(page[20..28], 10i64.to_le_bytes());
        assert_eq!(page[28..32], [5, 0, 0, 0]);
        assert_eq!(page[32..40], 20i64.to_le_bytes());
        assert_eq!(page[40..44], [6, 0, 0, 0]);
        assert!(page[44..].iter().all(|&b| b == 0));
        assert_eq!(Node::decode(&page).unwrap(), Node::Internal(node));
    }

    #[test]
    fn full_pages_fit_and_one_byte_more_does_not() {
        let mut leaf = LeafNode {
            entries: vec![(1, vec![0xAA; MAX_VALUE_LEN])],
            ..LeafNode::default()
        };
        let page = leaf.encode().unwrap();
        assert_eq!(page[12..16], [0x00, 0x10, 0, 0]);
        assert_eq!(Node::decode(&page).unwrap(), Node::Leaf(leaf.clone()));
        leaf.entries[0].1.push(0);
        assert!(matches!(
            leaf.encode(),
            Err(GlassError::NodeOverflow { size: 4097 })
        ));

        let mut node = InternalNode {
            parent: 0,
            keys: (0..MAX_INTERNAL_KEYS as i64).collect(),
            children: vec![1; MAX_INTERNAL_KEYS + 1],
        };
        assert!(Node::decode(&node.encode().unwrap()).is_ok());
        node.keys.push(i64::MAX);
        node.children.push(1);
        assert!(matches!(
            node.encode(),
            Err(GlassError::NodeOverflow { .. })
        ));
        node.children.pop();
        assert!(matches!(node.encode(), Err(GlassError::CorruptPage(_))));
    }

    #[test]
    fn decode_rejects_corrupt_pages() {
        let leaf = LeafNode {
            entries: vec![(1, b"x".to_vec())],
            ..LeafNode::default()
        };
        let good = leaf.encode().unwrap();
        let corrupt = |offset: usize, bytes: &[u8]| {
            let mut page = good;
            page[offset..offset + bytes.len()].copy_from_slice(bytes);
            Node::decode(&page)
        };
        // Free page, blank page, absurd count, absurd value length, bad offset.
        for result in [
            corrupt(0, &[3]),
            corrupt(0, &[0]),
            corrupt(2, &u16::MAX.to_le_bytes()),
            corrupt(24, &u32::MAX.to_le_bytes()),
            corrupt(12, &[99]),
        ] {
            assert!(matches!(result, Err(GlassError::CorruptPage(_))));
        }
    }
}
