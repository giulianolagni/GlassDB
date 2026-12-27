//! Read-only snapshots of the engine, for visualisation.
//!
//! Inspecting never changes anything: pages are read without touching the
//! buffer pool's recency or counters, and it works on a crashed database.
//!
//! # RAM and disk
//! "RAM" is what the engine would use now: the open transaction's staged page,
//! else the buffer pool frame. Page 0 is the header and catalog in memory over
//! the stored page. "Disk" is exactly what the storage holds. A page is
//! `out_of_sync` when it is in RAM and the storage differs or lacks it.
//!
//! A crashed database has nothing in RAM, so its `header`, `schema` and `tree`
//! describe the stored page 0 and pages. Until a checkpoint that tree may be
//! older than, or inconsistent with, what recovery will rebuild.

use std::collections::{BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::btree::{Node, NODE_HEADER_SIZE};
use crate::catalog::{TableSchema, CATALOG_OFFSET};
use crate::db::Database;
use crate::error::{GlassError, Result};
use crate::pager::{MAGIC, PAGE_TYPE_FREE, PAGE_TYPE_INTERNAL, PAGE_TYPE_LEAF};
use crate::storage::{PageData, PageId, StorageBackend, PAGE_SIZE};
use crate::wal::{WalBackend, WalEntrySummary};

const HEADER: &str = "HEADER";
const INTERNAL: &str = "INTERNAL";
const LEAF: &str = "LEAF";
const FREE: &str = "FREE";
const UNALLOCATED: &str = "UNALLOCATED";

/// Which copy of a page to look at. Serializes as `"ram"` or `"disk"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageSource {
    Ram,
    Disk,
}

/// The whole state of a database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbStateSnapshot {
    pub schema: Option<TableSchema>,
    pub crashed: bool,
    pub active_tx_id: Option<u64>,
    pub header: HeaderSnapshot,
    pub tree: TreeSnapshot,
    pub buffer_pool: BufferPoolSnapshot,
    pub disk: DiskSnapshot,
    pub wal: WalSnapshot,
}

/// The fields of page 0, as the open transaction sees them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderSnapshot {
    pub root_page_id: PageId,
    pub page_count: u32,
    pub freelist_head: PageId,
    pub max_keys_per_node: u32,
    pub last_checkpoint_lsn: u64,
}

/// The B+Tree, as far as it can be read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeSnapshot {
    /// Levels; `0` for an empty tree.
    pub depth: usize,
    pub node_count: usize,
    pub leaf_count: usize,
    pub root_page_id: PageId,
    /// Level by level from the root, left to right.
    pub nodes: Vec<TreeNodeSnapshot>,
}

/// One B+Tree page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeNodeSnapshot {
    pub page_id: PageId,
    /// `"INTERNAL"` or `"LEAF"`.
    pub node_type: String,
    /// `0` at the root.
    pub level: usize,
    pub parent_page_id: PageId,
    pub next_leaf_page_id: PageId,
    pub keys: Vec<i64>,
    /// Empty for leaves.
    pub children: Vec<PageId>,
    pub free_space_offset: u32,
    /// Empty for internal nodes.
    pub entries: Vec<LeafEntryPreview>,
}

/// One row of a leaf.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeafEntryPreview {
    pub key: i64,
    /// `column=value` pairs, or the size of a value that is not a row.
    pub preview: String,
}

/// The buffer pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BufferPoolSnapshot {
    pub capacity: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    /// From least to most recently used.
    pub frames: Vec<FrameSnapshot>,
}

/// One resident page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameSnapshot {
    pub page_id: PageId,
    pub dirty: bool,
    pub pin_count: u32,
    pub lsn: u64,
}

/// The database file compared with RAM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskSnapshot {
    /// Pages the storage holds.
    pub page_count: u32,
    /// As recorded in the stored page 0.
    pub last_checkpoint_lsn: u64,
    /// Every page that is stored or allocated.
    pub pages: Vec<DiskPageSnapshot>,
}

/// One page in both places. A missing copy has type `"UNALLOCATED"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskPageSnapshot {
    pub page_id: PageId,
    pub disk_page_type: String,
    pub ram_page_type: String,
    pub in_ram: bool,
    pub dirty: bool,
    pub out_of_sync: bool,
}

/// The write-ahead log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalSnapshot {
    pub next_lsn: u64,
    pub last_synced_lsn: u64,
    pub last_checkpoint_lsn: u64,
    pub size_bytes: u64,
    /// Whether the log ends in a truncated or damaged frame.
    pub corrupt_tail: bool,
    /// Recent frames, oldest first, including those a checkpoint removed.
    pub entries: Vec<WalEntrySummary>,
}

/// A labelled byte range `[start, end)` of a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRegion {
    pub start: usize,
    pub end: usize,
    /// `Header`, `Catalog`, `KeysCells`, `FreeSpace` or `Unallocated`.
    pub kind: String,
    pub label: String,
    pub description: String,
}

/// The raw bytes of a page, annotated.
///
/// A page absent from the requested source is 4096 zeros of type
/// `"UNALLOCATED"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageHexInspection {
    pub page_id: PageId,
    pub source: PageSource,
    pub size: usize,
    /// `HEADER`, `INTERNAL`, `LEAF`, `FREE` or `UNALLOCATED`.
    pub page_type: String,
    pub out_of_sync: bool,
    pub bytes: Vec<u8>,
    /// Disjoint, in order and covering the whole page.
    pub regions: Vec<ByteRegion>,
}

fn to_json(value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|error| GlassError::Serialization(error.to_string()))
}

impl DbStateSnapshot {
    /// The snapshot as JSON.
    pub fn to_json(&self) -> Result<String> {
        to_json(self)
    }
}

impl PageHexInspection {
    /// The inspection as JSON.
    pub fn to_json(&self) -> Result<String> {
        to_json(self)
    }
}

fn page_type(page_id: PageId, page: Option<&PageData>) -> &'static str {
    match page {
        Some(page) if page_id == 0 && page.starts_with(MAGIC) => HEADER,
        Some(page) if page_id != 0 => match page[0] {
            PAGE_TYPE_INTERNAL => INTERNAL,
            PAGE_TYPE_LEAF => LEAF,
            PAGE_TYPE_FREE => FREE,
            _ => UNALLOCATED,
        },
        _ => UNALLOCATED,
    }
}

fn u32_at(page: &PageData, offset: usize) -> u32 {
    let mut bytes = [0; 4];
    bytes.copy_from_slice(&page[offset..offset + 4]);
    u32::from_le_bytes(bytes)
}

fn regions(page_type: &str, page: &PageData) -> Vec<ByteRegion> {
    let mut regions = Vec::new();
    let mut add = |start: usize, end: usize, kind: &str, label: &str, description: String| {
        if start < end {
            regions.push(ByteRegion {
                start,
                end,
                kind: kind.to_owned(),
                label: label.to_owned(),
                description,
            });
        }
    };
    match page_type {
        HEADER => {
            let catalog_end = match TableSchema::decode_from(page) {
                Ok(Some(schema)) => CATALOG_OFFSET + schema.encoded_len(),
                _ => CATALOG_OFFSET,
            };
            add(
                0,
                CATALOG_OFFSET,
                "Header",
                "Database header",
                "magic, version, page size, root, page count, freelist, max keys, checkpoint LSN"
                    .to_owned(),
            );
            add(
                CATALOG_OFFSET,
                catalog_end,
                "Catalog",
                "Catalog",
                "table schema: magic, version, length, columns".to_owned(),
            );
            add(
                catalog_end,
                PAGE_SIZE,
                "FreeSpace",
                "Reserved",
                "unused space of page 0".to_owned(),
            );
        }
        INTERNAL | LEAF => {
            let used = (u32_at(page, 12) as usize).clamp(NODE_HEADER_SIZE, PAGE_SIZE);
            add(
                0,
                NODE_HEADER_SIZE,
                "Header",
                "Node header",
                "page type, flags, key count, parent, next leaf, free space offset".to_owned(),
            );
            let (label, description) = if page_type == LEAF {
                ("Cells", "key (i64), value length (u32), value")
            } else {
                (
                    "Keys and children",
                    "child (u32), then key (i64) and child pairs",
                )
            };
            add(
                NODE_HEADER_SIZE,
                used,
                "KeysCells",
                label,
                description.to_owned(),
            );
            add(
                used,
                PAGE_SIZE,
                "FreeSpace",
                "Free space",
                "zeros".to_owned(),
            );
        }
        FREE => {
            add(
                0,
                NODE_HEADER_SIZE,
                "Header",
                "Free page header",
                "page type and next free page".to_owned(),
            );
            add(
                NODE_HEADER_SIZE,
                PAGE_SIZE,
                "FreeSpace",
                "Free space",
                "zeros".to_owned(),
            );
        }
        _ => add(
            0,
            PAGE_SIZE,
            "Unallocated",
            "Unallocated",
            "no content in this source".to_owned(),
        ),
    }
    regions
}

fn preview(schema: Option<&TableSchema>, key: i64, value: &[u8]) -> String {
    let row = schema.and_then(|s| s.decode_row(key, value).ok().map(|row| (s, row)));
    match row {
        Some((schema, row)) => schema
            .columns
            .iter()
            .zip(row)
            .map(|(column, value)| format!("{}={value}", column.name))
            .collect::<Vec<_>>()
            .join(", "),
        None => format!("<{} bytes>", value.len()),
    }
}

impl<S: StorageBackend, W: WalBackend> Database<S, W> {
    /// RAM copy, or the stored one for pages that are not in RAM.
    fn latest_page(&mut self, page_id: PageId) -> Result<Option<PageData>> {
        match self.ram_page(page_id)? {
            Some(page) => Ok(Some(page)),
            None => self.disk_page(page_id),
        }
    }

    /// Walks the tree breadth first. Unreadable or repeated pages are skipped,
    /// as the stored tree of a crashed database can be inconsistent.
    fn tree_snapshot(&mut self) -> Result<TreeSnapshot> {
        let root_page_id = self.current_header().root_page_id;
        let schema = self.schema().cloned();
        let mut tree = TreeSnapshot {
            root_page_id,
            ..TreeSnapshot::default()
        };
        let mut queue = VecDeque::new();
        let mut seen = BTreeSet::new();
        if root_page_id != 0 {
            queue.push_back((root_page_id, 0));
            seen.insert(root_page_id);
        }
        while let Some((page_id, level)) = queue.pop_front() {
            let Some(page) = self.latest_page(page_id)? else {
                continue;
            };
            let Ok(node) = Node::decode(&page) else {
                continue;
            };
            let mut snapshot = TreeNodeSnapshot {
                page_id,
                node_type: LEAF.to_owned(),
                level,
                parent_page_id: 0,
                next_leaf_page_id: 0,
                keys: Vec::new(),
                children: Vec::new(),
                free_space_offset: u32_at(&page, 12),
                entries: Vec::new(),
            };
            match node {
                Node::Leaf(leaf) => {
                    tree.leaf_count += 1;
                    snapshot.parent_page_id = leaf.parent;
                    snapshot.next_leaf_page_id = leaf.next_leaf;
                    for (key, value) in &leaf.entries {
                        snapshot.keys.push(*key);
                        snapshot.entries.push(LeafEntryPreview {
                            key: *key,
                            preview: preview(schema.as_ref(), *key, value),
                        });
                    }
                }
                Node::Internal(internal) => {
                    snapshot.node_type = INTERNAL.to_owned();
                    snapshot.parent_page_id = internal.parent;
                    for &child in &internal.children {
                        if seen.insert(child) {
                            queue.push_back((child, level + 1));
                        }
                    }
                    snapshot.keys = internal.keys;
                    snapshot.children = internal.children;
                }
            }
            tree.depth = tree.depth.max(level + 1);
            tree.nodes.push(snapshot);
        }
        tree.node_count = tree.nodes.len();
        Ok(tree)
    }

    /// Levels of the tree, following first children, without disturbing the
    /// buffer pool.
    pub(crate) fn tree_depth(&mut self) -> Result<usize> {
        let mut page_id = self.current_header().root_page_id;
        let mut depth = 0;
        // Bounded, in case damaged pages form a cycle.
        while page_id != 0 && depth < self.current_header().page_count as usize {
            let Some(page) = self.latest_page(page_id)? else {
                break;
            };
            depth += 1;
            page_id = match Node::decode(&page)? {
                Node::Internal(node) => node.children.first().copied().unwrap_or(0),
                Node::Leaf(_) => 0,
            };
        }
        Ok(depth)
    }

    fn disk_snapshot(&mut self) -> Result<DiskSnapshot> {
        let stored = self.pool.pager().storage().page_count();
        let allocated = self.current_header().page_count;
        let last_checkpoint_lsn = self
            .disk_page(0)?
            .and_then(|page| crate::pager::DatabaseHeader::decode(&page).ok())
            .map_or(0, |header| header.last_checkpoint_lsn);
        let mut pages = Vec::new();
        for page_id in 0..stored.max(allocated) {
            let disk = self.disk_page(page_id)?;
            let ram = self.ram_page(page_id)?;
            let out_of_sync = ram.is_some() && ram != disk;
            let staged = self
                .transaction
                .as_ref()
                .is_some_and(|t| t.staged.contains_key(&page_id));
            let dirty_frame = self
                .pool
                .frames_lru_order()
                .iter()
                .any(|f| f.page_id == page_id && f.dirty);
            pages.push(DiskPageSnapshot {
                page_id,
                disk_page_type: page_type(page_id, disk.as_ref()).to_owned(),
                ram_page_type: page_type(page_id, ram.as_ref()).to_owned(),
                in_ram: ram.is_some(),
                dirty: staged || dirty_frame || (page_id == 0 && out_of_sync),
                out_of_sync,
            });
        }
        Ok(DiskSnapshot {
            page_count: stored,
            last_checkpoint_lsn,
            pages,
        })
    }

    fn wal_snapshot(&mut self) -> Result<WalSnapshot> {
        // The history remembers what was written; only reading the log tells
        // whether it is still intact.
        let scan = self.wal.read_frames()?;
        let intact: BTreeSet<u64> = scan.frames.iter().map(|f| f.lsn).collect();
        let mut entries = self.wal.history();
        for entry in entries.iter_mut().filter(|e| !e.checkpointed) {
            // Only downgrades: a damaged frame's LSN may have been reused.
            entry.crc_valid &= intact.contains(&entry.lsn);
        }
        Ok(WalSnapshot {
            next_lsn: self.wal.next_lsn(),
            last_synced_lsn: self.wal.last_synced_lsn(),
            last_checkpoint_lsn: self.pool.pager().header().last_checkpoint_lsn,
            size_bytes: self.wal.len(),
            corrupt_tail: scan.has_corrupt_tail(),
            entries,
        })
    }

    /// Everything a visualisation needs, without changing anything.
    pub fn inspect_state(&mut self) -> Result<DbStateSnapshot> {
        let header = self.current_header();
        let metrics = self.pool.metrics();
        let frames = self
            .pool
            .frames_lru_order()
            .into_iter()
            .map(|f| FrameSnapshot {
                page_id: f.page_id,
                dirty: f.dirty,
                pin_count: f.pin_count,
                lsn: f.page_lsn,
            })
            .collect();
        Ok(DbStateSnapshot {
            schema: self.schema().cloned(),
            crashed: self.crashed,
            active_tx_id: self.transaction.as_ref().map(|t| t.id),
            header: HeaderSnapshot {
                root_page_id: header.root_page_id,
                page_count: header.page_count,
                freelist_head: header.freelist_head,
                max_keys_per_node: header.max_keys_per_node,
                last_checkpoint_lsn: header.last_checkpoint_lsn,
            },
            tree: self.tree_snapshot()?,
            buffer_pool: BufferPoolSnapshot {
                capacity: self.pool.capacity(),
                hits: metrics.hits,
                misses: metrics.misses,
                evictions: metrics.evictions,
                frames,
            },
            disk: self.disk_snapshot()?,
            wal: self.wal_snapshot()?,
        })
    }

    /// The bytes of one page as held in `source`, with its regions.
    pub fn inspect_page_hex(
        &mut self,
        page_id: PageId,
        source: PageSource,
    ) -> Result<PageHexInspection> {
        let disk = self.disk_page(page_id)?;
        let ram = self.ram_page(page_id)?;
        let out_of_sync = ram.is_some() && ram != disk;
        let page = match source {
            PageSource::Ram => ram,
            PageSource::Disk => disk,
        };
        let page_type = page_type(page_id, page.as_ref());
        let page = page.unwrap_or([0; PAGE_SIZE]);
        Ok(PageHexInspection {
            page_id,
            source,
            size: PAGE_SIZE,
            page_type: page_type.to_owned(),
            out_of_sync,
            bytes: page.to_vec(),
            regions: regions(page_type, &page),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DbConfig;
    use crate::storage::MemoryBackend;
    use crate::wal::{FaultPoint, MemoryWalBackend, WalRecordType};

    type Db = Database<MemoryBackend, MemoryWalBackend>;

    fn table(rows: i64) -> Db {
        let mut db = Database::open(
            MemoryBackend::new(),
            MemoryWalBackend::new(),
            DbConfig::didactic(),
        )
        .unwrap();
        db.execute("CREATE TABLE t (id INT PRIMARY KEY, v TEXT)")
            .unwrap();
        for id in 1..=rows {
            db.execute(&format!("INSERT INTO t VALUES ({id}, 'v{id}')"))
                .unwrap();
        }
        db
    }

    fn assert_covers_page(page: &PageHexInspection) {
        assert_eq!((page.size, page.bytes.len()), (PAGE_SIZE, PAGE_SIZE));
        let mut end = 0;
        for region in &page.regions {
            assert_eq!(region.start, end, "{:?}", page.regions);
            assert!(region.end > region.start);
            end = region.end;
        }
        assert_eq!(end, PAGE_SIZE, "{:?}", page.regions);
    }

    fn out_of_sync(state: &DbStateSnapshot) -> Vec<PageId> {
        state
            .disk
            .pages
            .iter()
            .filter(|p| p.out_of_sync)
            .map(|p| p.page_id)
            .collect()
    }

    #[test]
    fn state_describes_the_tree_and_serializes() {
        let mut db = table(10);
        let state = db.inspect_state().unwrap();
        assert_eq!(state.schema.as_ref().unwrap().name, "t");
        assert!(!state.crashed);
        assert_eq!(state.active_tx_id, None);
        assert_eq!(state.header.max_keys_per_node, 3);

        let tree = &state.tree;
        assert!(tree.depth >= 2);
        assert_eq!(tree.node_count, tree.nodes.len());
        assert_eq!(tree.root_page_id, state.header.root_page_id);
        assert_eq!(tree.nodes[0].page_id, tree.root_page_id);
        assert_eq!((tree.nodes[0].level, tree.nodes[0].parent_page_id), (0, 0));
        let leaves: Vec<&TreeNodeSnapshot> =
            tree.nodes.iter().filter(|n| n.node_type == LEAF).collect();
        assert_eq!(leaves.len(), tree.leaf_count);
        for pair in leaves.windows(2) {
            assert_eq!(pair[0].next_leaf_page_id, pair[1].page_id);
            assert_eq!(pair[0].level, tree.depth - 1);
        }
        let keys: Vec<i64> = leaves.iter().flat_map(|n| n.keys.clone()).collect();
        assert_eq!(keys, (1..=10).collect::<Vec<_>>());
        assert_eq!(leaves[0].entries[0].preview, "id=1, v='v1'");
        for node in tree.nodes.iter().filter(|n| n.node_type == INTERNAL) {
            assert_eq!(node.children.len(), node.keys.len() + 1);
        }

        let json = state.to_json().unwrap();
        assert_eq!(
            serde_json::from_str::<DbStateSnapshot>(&json).unwrap(),
            state
        );
        assert!(json.contains(r#""record_type":"PAGE_WRITE""#));
    }

    #[test]
    fn inspecting_changes_nothing() {
        let mut db = table(20);
        let metrics = db.pool().metrics();
        let frames = db.pool().frames_lru_order();
        let logged = db.wal().len();
        let first = db.inspect_state().unwrap();
        for page_id in 0..first.header.page_count + 2 {
            db.inspect_page_hex(page_id, PageSource::Ram).unwrap();
            db.inspect_page_hex(page_id, PageSource::Disk).unwrap();
        }
        assert_eq!(db.inspect_state().unwrap(), first);
        assert_eq!(db.pool().metrics(), metrics);
        assert_eq!(db.pool().frames_lru_order(), frames);
        assert_eq!(db.wal().len(), logged);
    }

    #[test]
    fn frames_are_listed_from_least_to_most_recently_used() {
        let mut db = table(12);
        db.execute("SELECT * FROM t WHERE id = 1").unwrap();
        db.execute("SELECT * FROM t WHERE id = 12").unwrap();
        let state = db.inspect_state().unwrap();
        let pool = &state.buffer_pool;
        assert_eq!(pool.capacity, 4);
        assert_eq!(pool.frames.len(), 4);
        assert!(pool.hits > 0 && pool.misses > 0 && pool.evictions > 0);
        let listed: Vec<PageId> = pool.frames.iter().map(|f| f.page_id).collect();
        let expected: Vec<PageId> = db
            .pool()
            .frames_lru_order()
            .iter()
            .map(|f| f.page_id)
            .collect();
        assert_eq!(listed, expected);
        // The last lookup ended on the rightmost leaf.
        let leaf = state.tree.nodes.iter().find(|n| n.keys.contains(&12));
        assert_eq!(listed.last().copied(), leaf.map(|n| n.page_id));
    }

    #[test]
    fn checkpoint_brings_disk_in_sync_with_ram() {
        let mut db = table(3);
        let before = db.inspect_state().unwrap();
        assert!(out_of_sync(&before).contains(&0));
        assert!(out_of_sync(&before).contains(&1));
        let page = &before.disk.pages[1];
        assert_eq!(page.disk_page_type, UNALLOCATED);
        assert_eq!(page.ram_page_type, LEAF);
        assert!(page.in_ram && page.dirty);
        let ram = db.inspect_page_hex(1, PageSource::Ram).unwrap();
        let disk = db.inspect_page_hex(1, PageSource::Disk).unwrap();
        assert_ne!(ram.bytes, disk.bytes);
        assert!(ram.out_of_sync && disk.out_of_sync);
        assert_eq!(
            (ram.page_type.as_str(), disk.page_type.as_str()),
            (LEAF, UNALLOCATED)
        );

        db.execute("CHECKPOINT").unwrap();
        let after = db.inspect_state().unwrap();
        assert_eq!(out_of_sync(&after), Vec::<PageId>::new());
        assert!(after.wal.entries.iter().all(|e| e.checkpointed));
        assert_eq!(after.wal.size_bytes, 0);
        assert_eq!(
            after.disk.last_checkpoint_lsn,
            after.wal.last_checkpoint_lsn
        );
        assert!(after.wal.last_checkpoint_lsn > 0);

        // A split makes existing stored pages differ from RAM.
        db.execute("INSERT INTO t VALUES (4, 'd')").unwrap();
        let ram = db.inspect_page_hex(1, PageSource::Ram).unwrap();
        let disk = db.inspect_page_hex(1, PageSource::Disk).unwrap();
        assert_eq!(
            (ram.page_type.as_str(), disk.page_type.as_str()),
            (LEAF, LEAF)
        );
        assert_ne!(ram.bytes, disk.bytes);
        assert!(out_of_sync(&db.inspect_state().unwrap()).contains(&1));
        db.execute("CHECKPOINT").unwrap();
        assert_eq!(
            out_of_sync(&db.inspect_state().unwrap()),
            Vec::<PageId>::new()
        );
    }

    #[test]
    fn hex_regions_cover_every_kind_of_page() {
        let mut db = table(12);
        for id in 1..=9 {
            db.execute(&format!("DELETE FROM t WHERE id = {id}"))
                .unwrap();
        }
        db.execute("CHECKPOINT").unwrap();
        let state = db.inspect_state().unwrap();
        let mut types = BTreeSet::new();
        for page_id in 0..=state.disk.page_count {
            for source in [PageSource::Ram, PageSource::Disk] {
                let page = db.inspect_page_hex(page_id, source).unwrap();
                assert_covers_page(&page);
                types.insert(page.page_type);
            }
        }
        assert!(types.contains(HEADER) && types.contains(LEAF));
        assert!(types.contains(FREE) && types.contains(UNALLOCATED));

        let header = db.inspect_page_hex(0, PageSource::Disk).unwrap();
        let catalog_end = CATALOG_OFFSET + state.schema.unwrap().encoded_len();
        let ranges: Vec<(&str, usize, usize)> = header
            .regions
            .iter()
            .map(|r| (r.kind.as_str(), r.start, r.end))
            .collect();
        assert_eq!(
            ranges,
            [
                ("Header", 0, 36),
                ("Catalog", 36, catalog_end),
                ("FreeSpace", catalog_end, 4096)
            ]
        );
        let root = db
            .inspect_page_hex(state.header.root_page_id, PageSource::Disk)
            .unwrap();
        let kinds: Vec<&str> = root.regions.iter().map(|r| r.kind.as_str()).collect();
        assert_eq!(kinds, ["Header", "KeysCells", "FreeSpace"]);
        assert_eq!(
            serde_json::to_string(&PageSource::Disk).unwrap(),
            r#""disk""#
        );
        assert!(root.to_json().unwrap().contains(r#""source":"disk""#));
    }

    #[test]
    fn wal_timeline_has_valid_checksums_until_the_tail_is_damaged() {
        let mut db = table(2);
        let state = db.inspect_state().unwrap();
        assert!(!state.wal.corrupt_tail);
        assert!(state.wal.entries.iter().all(|e| e.crc_valid && e.synced));
        assert_eq!(state.wal.entries[0].record_type, WalRecordType::Begin);
        let wal = db.wal().backend();
        let mut offset = 0;
        for entry in &state.wal.entries {
            let len = 25 + entry.payload_len as usize + 4;
            let frame = &wal.bytes()[offset..offset + len];
            assert_eq!(entry.crc32, crc32fast::hash(&frame[..len - 4]));
            offset += len;
        }
        assert_eq!(offset as u64, state.wal.size_bytes);

        db.fault_injector_mut().arm(FaultPoint::CorruptWalTail);
        assert!(db.execute("INSERT INTO t VALUES (3, 'c')").is_err());
        let damaged = db.inspect_state().unwrap().wal;
        assert!(damaged.corrupt_tail);
        assert!(!damaged.entries.last().unwrap().crc_valid);
    }

    #[test]
    fn insert_crash_inspect_recover_select() {
        let mut db = table(3);
        db.execute("CHECKPOINT").unwrap();
        for id in 4..=25 {
            db.execute(&format!("INSERT INTO t VALUES ({id}, 'v{id}')"))
                .unwrap();
        }
        let rows = db.execute("SELECT * FROM t").unwrap().rows;
        assert_eq!(rows.len(), 25);
        let logged = db.wal().len();
        let stored = |db: &mut Db| {
            (0..db.pool().pager().storage().page_count())
                .map(|id| db.inspect_page_hex(id, PageSource::Disk).unwrap().bytes)
                .collect::<Vec<_>>()
        };
        let before = stored(&mut db);
        db.simulate_crash().unwrap();
        assert_eq!(stored(&mut db), before, "a crash writes nothing");

        let state = db.inspect_state().unwrap();
        assert!(state.crashed);
        assert_eq!(state.buffer_pool.frames, []);
        assert_eq!(state.wal.size_bytes, logged);
        assert!(state.schema.is_some());
        assert!(state.disk.pages.iter().all(|p| !p.in_ram && !p.dirty));
        let stored_keys: usize = state
            .tree
            .nodes
            .iter()
            .filter(|n| n.node_type == LEAF)
            .map(|n| n.keys.len())
            .sum();
        assert!(stored_keys < 25, "the stored tree is the old one");
        let ram = db.inspect_page_hex(1, PageSource::Ram).unwrap();
        assert_eq!(ram.page_type, UNALLOCATED);
        assert_covers_page(&ram);
        assert_covers_page(&db.inspect_page_hex(0, PageSource::Disk).unwrap());

        db.recover().unwrap();
        assert!(!db.inspect_state().unwrap().crashed);
        assert_eq!(db.execute("SELECT * FROM t").unwrap().rows, rows);
        db.assert_tree_invariants().unwrap();
    }

    #[test]
    fn open_transaction_shows_its_staged_pages() {
        let mut db = table(3);
        db.execute("CHECKPOINT").unwrap();
        db.execute("BEGIN").unwrap();
        db.execute("INSERT INTO t VALUES (4, 'd')").unwrap();
        let state = db.inspect_state().unwrap();
        assert!(state.active_tx_id.is_some());
        assert_eq!(state.tree.depth, 2);
        assert!(out_of_sync(&state).contains(&1));
        db.execute("ROLLBACK").unwrap();
        let state = db.inspect_state().unwrap();
        assert_eq!(state.tree.depth, 1);
        assert_eq!(out_of_sync(&state), Vec::<PageId>::new());
    }
}
