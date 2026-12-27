//! Page allocation and the database header (page 0).
//!
//! # Freelist
//! A free page has `PAGE_TYPE_FREE` at byte `[0]` and the id of the next free
//! page (`u32`, `0` = end) at bytes `[8..12]`; all other bytes are zero. Reuse
//! is LIFO.
//!
//! # Crash behaviour
//! A [`Pager`] on its own does not make multi-page operations atomic. Writes
//! are ordered so that a failed write between two steps leaks a page instead
//! of linking a live page into the freelist. Atomicity and durability come
//! from [`Database`](crate::Database), which logs every page image to the WAL
//! before it reaches this layer.

use crate::catalog::TableSchema;
use crate::config::DbConfig;
use crate::error::{GlassError, Result};
use crate::storage::{PageData, PageId, StorageBackend, PAGE_SIZE};

/// Magic bytes at the start of page 0.
pub const MAGIC: &[u8; 8] = b"GLASSDB\0";
/// On-disk format version.
pub const FORMAT_VERSION: u16 = 1;
/// `page_type` of an internal B+Tree node.
pub const PAGE_TYPE_INTERNAL: u8 = 1;
/// `page_type` of a leaf B+Tree node.
pub const PAGE_TYPE_LEAF: u8 = 2;
/// `page_type` of a page in the freelist.
pub const PAGE_TYPE_FREE: u8 = 3;

const FREE_NEXT_OFFSET: usize = 8;

fn read_array<const N: usize>(page: &PageData, offset: usize) -> [u8; N] {
    let mut bytes = [0; N];
    bytes.copy_from_slice(&page[offset..offset + N]);
    bytes
}

/// Writes and syncs page 0 of an empty storage.
pub(crate) fn initialize_storage<S: StorageBackend>(
    storage: &mut S,
    config: &DbConfig,
) -> Result<DatabaseHeader> {
    let header = DatabaseHeader {
        root_page_id: 0,
        page_count: 1,
        freelist_head: 0,
        max_keys_per_node: config.max_keys_per_node,
        last_checkpoint_lsn: 0,
    };
    let mut page = [0; PAGE_SIZE];
    header.encode_into(&mut page);
    storage.write_page(0, &page)?;
    storage.sync()?;
    Ok(header)
}

fn write_bytes(page: &mut PageData, offset: usize, bytes: &[u8]) {
    page[offset..offset + bytes.len()].copy_from_slice(bytes);
}

/// Decoded form of the fixed fields of page 0 (`[0..36]`, little-endian).
/// Magic, version and page size are constants and are not stored here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatabaseHeader {
    /// Root of the B+Tree, `0` when empty.
    pub root_page_id: PageId,
    /// Total number of pages, header included.
    pub page_count: u32,
    /// First page of the freelist, `0` when empty.
    pub freelist_head: PageId,
    /// Maximum keys per B+Tree node.
    pub max_keys_per_node: u32,
    /// LSN of the last checkpoint.
    pub last_checkpoint_lsn: u64,
}

impl DatabaseHeader {
    /// Writes bytes `[0..36]`, leaving the reserved area untouched.
    pub fn encode_into(&self, page: &mut PageData) {
        write_bytes(page, 0, MAGIC);
        write_bytes(page, 8, &FORMAT_VERSION.to_le_bytes());
        write_bytes(page, 10, &(PAGE_SIZE as u16).to_le_bytes());
        write_bytes(page, 12, &self.root_page_id.to_le_bytes());
        write_bytes(page, 16, &self.page_count.to_le_bytes());
        write_bytes(page, 20, &self.freelist_head.to_le_bytes());
        write_bytes(page, 24, &self.max_keys_per_node.to_le_bytes());
        write_bytes(page, 28, &self.last_checkpoint_lsn.to_le_bytes());
    }

    /// Reads and validates page 0.
    pub fn decode(page: &PageData) -> Result<Self> {
        if &read_array::<8>(page, 0) != MAGIC {
            return Err(GlassError::InvalidMagic);
        }
        let version = u16::from_le_bytes(read_array(page, 8));
        if version != FORMAT_VERSION {
            return Err(GlassError::UnsupportedVersion(version));
        }
        let page_size = u16::from_le_bytes(read_array(page, 10));
        if usize::from(page_size) != PAGE_SIZE {
            return Err(GlassError::InvalidPageSize(page_size));
        }
        Ok(Self {
            root_page_id: u32::from_le_bytes(read_array(page, 12)),
            page_count: u32::from_le_bytes(read_array(page, 16)),
            freelist_head: u32::from_le_bytes(read_array(page, 20)),
            max_keys_per_node: u32::from_le_bytes(read_array(page, 24)),
            last_checkpoint_lsn: u64::from_le_bytes(read_array(page, 28)),
        })
    }
}

/// Decodes the header and catalog stored in page 0.
fn read_page_zero<S: StorageBackend>(
    storage: &mut S,
) -> Result<(DatabaseHeader, Option<TableSchema>)> {
    let mut page = [0; PAGE_SIZE];
    storage.read_page(0, &mut page)?;
    let header = DatabaseHeader::decode(&page)?;
    Ok((header, TableSchema::decode_from(&page)?))
}

/// Owns the storage and keeps page 0 consistent with it.
#[derive(Debug)]
pub struct Pager<S: StorageBackend> {
    storage: S,
    header: DatabaseHeader,
    /// Committed table definition. `None` leaves `[36..4096]` of page 0 as is.
    catalog: Option<TableSchema>,
}

impl<S: StorageBackend> Pager<S> {
    /// Opens a database, initialising it if the storage is empty.
    ///
    /// For an existing database the persisted `max_keys_per_node` wins over
    /// the one in `config`. If the storage holds more pages than the header
    /// records (interrupted append), the storage count is adopted.
    pub fn open(mut storage: S, config: &DbConfig) -> Result<Self> {
        config.validate()?;

        if storage.page_count() == 0 {
            let header = initialize_storage(&mut storage, config)?;
            return Ok(Self::attach(storage, header));
        }

        let (header, catalog) = read_page_zero(&mut storage)?;
        let mut pager = Self {
            storage,
            header,
            catalog,
        };
        pager.validate_and_repair()?;
        Ok(pager)
    }

    /// Checks the header just read against the storage, adopting the storage
    /// page count if an append was interrupted.
    fn validate_and_repair(&mut self) -> Result<()> {
        let storage_pages = self.storage.page_count();
        let header = self.header;
        if header.page_count == 0 || header.page_count > storage_pages {
            return Err(GlassError::CorruptPage(format!(
                "header records {} pages but storage holds {storage_pages}",
                header.page_count
            )));
        }
        if header.root_page_id >= header.page_count || header.freelist_head >= header.page_count {
            return Err(GlassError::CorruptPage(
                "header references a page out of bounds".to_owned(),
            ));
        }
        if header.max_keys_per_node < 2 {
            return Err(GlassError::CorruptPage(
                "header max_keys_per_node is below 2".to_owned(),
            ));
        }
        if header.page_count != storage_pages {
            self.header.page_count = storage_pages;
            self.flush_header()?;
        }
        Ok(())
    }

    /// Replaces the in-memory header and catalog with what page 0 holds,
    /// writing nothing.
    pub(crate) fn reload_page_zero(&mut self) -> Result<()> {
        (self.header, self.catalog) = read_page_zero(&mut self.storage)?;
        Ok(())
    }

    /// [`Self::reload_page_zero`] with the checks of [`Self::open`].
    pub(crate) fn reload(&mut self) -> Result<()> {
        self.reload_page_zero()?;
        self.validate_and_repair()
    }

    /// Wraps a storage whose page 0 is already known to match `header`. The
    /// catalog area of page 0 is left untouched.
    pub(crate) fn attach(storage: S, header: DatabaseHeader) -> Self {
        Self {
            storage,
            header,
            catalog: None,
        }
    }

    /// Adopts a committed header and catalog in memory only. Page 0 reaches
    /// storage with the next [`Self::flush_header`], so that until a
    /// checkpoint the file never depends on a commit record that could still
    /// turn out torn.
    pub(crate) fn adopt(&mut self, header: DatabaseHeader, catalog: Option<TableSchema>) {
        self.header = header;
        self.catalog = catalog;
    }

    /// The committed table definition.
    pub fn catalog(&self) -> Option<&TableSchema> {
        self.catalog.as_ref()
    }

    fn check_bounds(&self, page_id: PageId) -> Result<()> {
        if page_id < self.header.page_count {
            Ok(())
        } else {
            Err(GlassError::PageOutOfBounds {
                page_id,
                page_count: self.header.page_count,
            })
        }
    }

    /// Reads an allocated page, page 0 included.
    pub fn read_page(&mut self, page_id: PageId) -> Result<PageData> {
        self.check_bounds(page_id)?;
        let mut page = [0; PAGE_SIZE];
        self.storage.read_page(page_id, &mut page)?;
        Ok(page)
    }

    /// Overwrites an allocated page. Page 0 is rejected; use the header API.
    pub fn write_page(&mut self, page_id: PageId, data: &PageData) -> Result<()> {
        if page_id == 0 {
            return Err(GlassError::HeaderPageAccess);
        }
        self.check_bounds(page_id)?;
        // Pages of committed transactions are written back in any order, so
        // the storage may have to grow first. Resizing before writing keeps
        // the file a whole number of pages.
        if page_id >= self.storage.page_count() {
            self.storage.truncate(page_id.saturating_add(1))?;
        }
        self.storage.write_page(page_id, data)
    }

    /// Returns a zeroed page, reusing the freelist before growing the file.
    pub fn allocate_page(&mut self) -> Result<PageId> {
        let zeroed = [0; PAGE_SIZE];
        let mut header = self.header;
        let head = header.freelist_head;

        if head != 0 {
            let page = self.read_page(head)?;
            let next = u32::from_le_bytes(read_array(&page, FREE_NEXT_OFFSET));
            if page[0] != PAGE_TYPE_FREE || next >= header.page_count || next == head {
                return Err(GlassError::CorruptPage(format!(
                    "freelist entry {head} is invalid"
                )));
            }
            header.freelist_head = next;
            self.commit_header(header)?;
            self.storage.write_page(head, &zeroed)?;
            return Ok(head);
        }

        let page_id = header.page_count;
        header.page_count = page_id.checked_add(1).ok_or(GlassError::PageOutOfBounds {
            page_id,
            page_count: page_id,
        })?;
        self.storage.write_page(page_id, &zeroed)?;
        self.commit_header(header)?;
        Ok(page_id)
    }

    /// Pushes a page onto the freelist.
    pub fn free_page(&mut self, page_id: PageId) -> Result<()> {
        if page_id == 0 {
            return Err(GlassError::InvalidFree {
                page_id,
                reason: "page 0 is the database header",
            });
        }
        if self.read_page(page_id)?[0] == PAGE_TYPE_FREE {
            return Err(GlassError::InvalidFree {
                page_id,
                reason: "page is already free",
            });
        }
        let mut page = [0; PAGE_SIZE];
        page[0] = PAGE_TYPE_FREE;
        write_bytes(
            &mut page,
            FREE_NEXT_OFFSET,
            &self.header.freelist_head.to_le_bytes(),
        );
        self.storage.write_page(page_id, &page)?;
        let mut header = self.header;
        header.freelist_head = page_id;
        self.commit_header(header)
    }

    /// Persists `header` and only then adopts it in memory. Read-modify-write
    /// preserves the reserved area of page 0.
    fn commit_header(&mut self, header: DatabaseHeader) -> Result<()> {
        let mut page = [0; PAGE_SIZE];
        self.storage.read_page(0, &mut page)?;
        header.encode_into(&mut page);
        if let Some(catalog) = &self.catalog {
            catalog.encode_into(&mut page)?;
        }
        self.storage.write_page(0, &page)?;
        self.header = header;
        Ok(())
    }

    /// Rewrites the header fields of page 0 (does not sync).
    pub fn flush_header(&mut self) -> Result<()> {
        self.commit_header(self.header)
    }

    /// Makes all writes durable.
    pub fn sync(&mut self) -> Result<()> {
        self.storage.sync()
    }

    /// Current header.
    pub fn header(&self) -> &DatabaseHeader {
        &self.header
    }

    /// Sets and writes the B+Tree root (`0` = empty tree).
    pub fn set_root_page_id(&mut self, page_id: PageId) -> Result<()> {
        self.check_bounds(page_id)?;
        let mut header = self.header;
        header.root_page_id = page_id;
        self.commit_header(header)
    }

    /// Sets and writes the last checkpoint LSN.
    pub fn set_last_checkpoint_lsn(&mut self, lsn: u64) -> Result<()> {
        let mut header = self.header;
        header.last_checkpoint_lsn = lsn;
        self.commit_header(header)
    }

    /// Read access to the backend.
    pub fn storage(&self) -> &S {
        &self.storage
    }

    /// Raw access to the backend. Changing the header fields or the page count
    /// through it desynchronises the pager.
    pub fn storage_mut(&mut self) -> &mut S {
        &mut self.storage
    }

    /// Releases the backend.
    pub fn into_storage(self) -> S {
        self.storage
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::MemoryBackend;

    fn new_pager() -> Pager<MemoryBackend> {
        Pager::open(MemoryBackend::new(), &DbConfig::didactic()).unwrap()
    }

    fn reopen(storage: MemoryBackend) -> Result<Pager<MemoryBackend>> {
        Pager::open(storage, &DbConfig::default())
    }

    #[test]
    fn creates_page_zero_with_exact_layout() {
        let mut pager = new_pager();
        let page = pager.read_page(0).unwrap();
        assert_eq!(&page[0..8], b"GLASSDB\0");
        assert_eq!(page[8..10], [1, 0]);
        assert_eq!(page[10..12], [0x00, 0x10]);
        assert_eq!(page[12..16], [0, 0, 0, 0]);
        assert_eq!(page[16..20], [1, 0, 0, 0]);
        assert_eq!(page[20..24], [0, 0, 0, 0]);
        assert_eq!(page[24..28], [3, 0, 0, 0]);
        assert_eq!(page[28..36], [0; 8]);
        assert!(page[36..].iter().all(|&b| b == 0));
    }

    #[test]
    fn header_fields_are_little_endian_at_their_offsets() {
        let mut pager = new_pager();
        let first = pager.allocate_page().unwrap();
        let second = pager.allocate_page().unwrap();
        pager.set_root_page_id(first).unwrap();
        pager.free_page(second).unwrap();
        pager
            .set_last_checkpoint_lsn(0x0102_0304_0506_0708)
            .unwrap();
        let page = pager.read_page(0).unwrap();
        assert_eq!(page[12..16], [1, 0, 0, 0]);
        assert_eq!(page[16..20], [3, 0, 0, 0]);
        assert_eq!(page[20..24], [2, 0, 0, 0]);
        assert_eq!(page[28..36], [8, 7, 6, 5, 4, 3, 2, 1]);

        let reopened = reopen(pager.into_storage()).unwrap();
        assert_eq!(reopened.header().root_page_id, 1);
        assert_eq!(reopened.header().max_keys_per_node, 3);
        assert_eq!(reopened.header().last_checkpoint_lsn, 0x0102_0304_0506_0708);
    }

    #[test]
    fn flush_preserves_reserved_area() {
        let mut pager = new_pager();
        let mut page = pager.read_page(0).unwrap();
        page[36] = 0xAB;
        page[4095] = 0xCD;
        pager.storage_mut().write_page(0, &page).unwrap();
        pager.set_last_checkpoint_lsn(9).unwrap();
        pager.flush_header().unwrap();
        let page = pager.read_page(0).unwrap();
        assert_eq!((page[36], page[4095]), (0xAB, 0xCD));
    }

    #[test]
    fn rejects_corrupted_header() {
        let corrupt = |offset: usize, value: u8| {
            let mut storage = new_pager().into_storage();
            let mut page = [0; PAGE_SIZE];
            storage.read_page(0, &mut page).unwrap();
            page[offset] = value;
            storage.write_page(0, &page).unwrap();
            reopen(storage).unwrap_err()
        };
        assert!(matches!(corrupt(0, b'X'), GlassError::InvalidMagic));
        assert!(matches!(corrupt(8, 2), GlassError::UnsupportedVersion(2)));
        assert!(matches!(
            corrupt(11, 0x20),
            GlassError::InvalidPageSize(8192)
        ));
        assert!(matches!(corrupt(16, 9), GlassError::CorruptPage(_)));
        assert!(matches!(corrupt(20, 9), GlassError::CorruptPage(_)));
    }

    #[test]
    fn adopts_storage_count_after_interrupted_append() {
        let mut storage = new_pager().into_storage();
        storage.write_page(1, &[0; PAGE_SIZE]).unwrap();
        let mut pager = reopen(storage).unwrap();
        assert_eq!(pager.header().page_count, 2);
        assert_eq!(pager.read_page(0).unwrap()[16..20], [2, 0, 0, 0]);
    }

    #[test]
    fn protects_header_page_and_bounds() {
        let mut pager = new_pager();
        let zeroed = [0; PAGE_SIZE];
        assert!(matches!(
            pager.write_page(0, &zeroed),
            Err(GlassError::HeaderPageAccess)
        ));
        assert!(matches!(
            pager.write_page(1, &zeroed),
            Err(GlassError::PageOutOfBounds { .. })
        ));
        assert!(pager.set_root_page_id(5).is_err());
    }

    #[test]
    fn freelist_is_lifo_persistent_and_returns_zeroed_pages() {
        let mut pager = new_pager();
        for expected in 1..=3 {
            assert_eq!(pager.allocate_page().unwrap(), expected);
            pager.write_page(expected, &[0xEE; PAGE_SIZE]).unwrap();
        }
        pager.free_page(1).unwrap();
        pager.free_page(3).unwrap();
        let freed = pager.read_page(3).unwrap();
        assert_eq!(freed[0], PAGE_TYPE_FREE);
        assert_eq!(freed[8..12], [1, 0, 0, 0]);

        let mut pager = reopen(pager.into_storage()).unwrap();
        assert_eq!(pager.header().freelist_head, 3);
        assert_eq!(pager.allocate_page().unwrap(), 3);
        assert_eq!(pager.read_page(3).unwrap(), [0; PAGE_SIZE]);
        assert_eq!(pager.allocate_page().unwrap(), 1);
        assert_eq!(pager.header().freelist_head, 0);
        assert_eq!(pager.allocate_page().unwrap(), 4);
    }

    #[test]
    fn rejects_invalid_frees() {
        let mut pager = new_pager();
        let id = pager.allocate_page().unwrap();
        assert!(matches!(
            pager.free_page(0),
            Err(GlassError::InvalidFree { .. })
        ));
        assert!(matches!(
            pager.free_page(7),
            Err(GlassError::PageOutOfBounds { .. })
        ));
        pager.free_page(id).unwrap();
        assert!(matches!(
            pager.free_page(id),
            Err(GlassError::InvalidFree { .. })
        ));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn freelist_survives_file_reopen() {
        use crate::storage::test_support::TempFile;
        use crate::storage::FileBackend;

        let temp = TempFile::new();
        let config = DbConfig::didactic();
        {
            let backend = FileBackend::open(&temp.0).unwrap();
            let mut pager = Pager::open(backend, &config).unwrap();
            pager.allocate_page().unwrap();
            pager.allocate_page().unwrap();
            pager.free_page(1).unwrap();
            pager.sync().unwrap();
        }
        let backend = FileBackend::open(&temp.0).unwrap();
        let mut pager = Pager::open(backend, &config).unwrap();
        assert_eq!(pager.header().page_count, 3);
        assert_eq!(pager.allocate_page().unwrap(), 1);
    }
}
