//! Fixed-capacity page cache with pinning and LRU eviction.
//!
//! # Rules
//! * Page 0 is never cached: the header is owned by the [`Pager`], so every
//!   pool operation on it fails with [`GlassError::HeaderPageAccess`].
//! * Changes made through a `&mut PageData` are persisted only if the page is
//!   marked dirty with `unpin_page(id, true)`. Unmarked changes may be lost.
//!   Pages from [`BufferPool::new_page`] start dirty.
//! * Recency is updated by `fetch_page`, `fetch_page_mut` and `new_page`, not
//!   by unpinning or flushing.
//! * Writing through [`BufferPool::pager_mut`] bypasses the cache.
//! * WAL rule: a frame carries the LSN of the log record that produced it and
//!   is written back only once the log is synced up to that LSN. Pages changed
//!   directly through the pool have LSN `0` and are not covered by the WAL;
//!   use [`Database`](crate::Database) for durable, atomic changes.

use crate::error::{GlassError, Result};
use crate::pager::Pager;
use crate::storage::{PageData, PageId, StorageBackend};
use crate::trace::{TraceCollector, TraceEvent};

/// Cache counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BufferPoolMetrics {
    /// Fetches served from RAM.
    pub hits: u64,
    /// Fetches that read from storage.
    pub misses: u64,
    /// Frames removed to make room.
    pub evictions: u64,
}

/// Snapshot of one resident frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameInfo {
    /// Cached page.
    pub page_id: PageId,
    /// Whether it must be written back.
    pub dirty: bool,
    /// Number of outstanding pins.
    pub pin_count: u32,
    /// LSN of the WAL record that produced this content, `0` if none.
    pub page_lsn: u64,
}

#[derive(Debug)]
struct Frame {
    info: FrameInfo,
    last_used: u64,
    data: Box<PageData>,
}

/// LRU buffer pool on top of a [`Pager`].
#[derive(Debug)]
pub struct BufferPool<S: StorageBackend> {
    pager: Pager<S>,
    capacity: usize,
    frames: Vec<Frame>,
    clock: u64,
    metrics: BufferPoolMetrics,
    /// Highest LSN known to be durable in the WAL.
    synced_lsn: u64,
    /// Highest page LSN written back to storage.
    flushed_lsn: u64,
    trace: TraceCollector,
    /// Whether this pool reports its cache activity to `trace`. The private
    /// pool of a transaction does not: only its node events matter.
    cache_events: bool,
}

impl<S: StorageBackend> BufferPool<S> {
    /// Creates a pool with `capacity` frames.
    pub fn new(pager: Pager<S>, capacity: usize) -> Result<Self> {
        if capacity == 0 {
            return Err(GlassError::InvalidConfig(
                "buffer_pool_capacity must be at least 1".to_owned(),
            ));
        }
        Ok(Self {
            pager,
            capacity,
            frames: Vec::new(),
            clock: 0,
            metrics: BufferPoolMetrics::default(),
            synced_lsn: 0,
            flushed_lsn: 0,
            trace: TraceCollector::new(),
            cache_events: false,
        })
    }

    /// Connects the pool, and the tree running on it, to `trace`.
    pub(crate) fn set_trace(&mut self, trace: TraceCollector, cache_events: bool) {
        self.trace = trace;
        self.cache_events = cache_events;
    }

    /// Where the tree running on this pool reports to.
    pub(crate) fn trace(&self) -> &TraceCollector {
        &self.trace
    }

    fn record(&self, make: impl FnOnce() -> TraceEvent) {
        if self.cache_events {
            self.trace.record_with(make);
        }
    }

    /// Borrows a resident page without pinning it, counting a hit or changing
    /// its recency. For inspection.
    pub fn peek(&self, page_id: PageId) -> Option<&PageData> {
        self.position(page_id)
            .map(|index| &*self.frames[index].data)
    }

    /// Forgets every frame and counter, as a power failure would.
    pub(crate) fn reset(&mut self) {
        self.frames.clear();
        self.clock = 0;
        self.metrics = BufferPoolMetrics::default();
        self.synced_lsn = 0;
        self.flushed_lsn = 0;
    }

    fn position(&self, page_id: PageId) -> Option<usize> {
        self.frames.iter().position(|f| f.info.page_id == page_id)
    }

    fn resident(&self, page_id: PageId) -> Result<usize> {
        if page_id == 0 {
            return Err(GlassError::HeaderPageAccess);
        }
        self.position(page_id)
            .ok_or(GlassError::PageNotInPool(page_id))
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    fn write_back(&mut self, index: usize) -> Result<()> {
        let frame = &mut self.frames[index];
        if frame.info.dirty {
            if frame.info.page_lsn > self.synced_lsn {
                return Err(GlassError::WalRuleViolation {
                    page_id: frame.info.page_id,
                    page_lsn: frame.info.page_lsn,
                    synced_lsn: self.synced_lsn,
                });
            }
            self.pager.write_page(frame.info.page_id, &frame.data)?;
            frame.info.dirty = false;
            self.flushed_lsn = self.flushed_lsn.max(frame.info.page_lsn);
            let page_id = frame.info.page_id;
            self.record(|| TraceEvent::PageWrite {
                page_id,
                target: "disk".to_owned(),
            });
        }
        Ok(())
    }

    /// Ensures a free slot, evicting the least recently used unpinned frame.
    /// The victim stays resident if writing it back fails.
    fn make_room(&mut self) -> Result<()> {
        if self.frames.len() < self.capacity {
            return Ok(());
        }
        let victim = self
            .frames
            .iter()
            .enumerate()
            .filter(|(_, f)| f.info.pin_count == 0)
            .min_by_key(|(_, f)| f.last_used)
            .map(|(index, _)| index)
            .ok_or(GlassError::BufferPoolFull)?;
        let FrameInfo { page_id, dirty, .. } = self.frames[victim].info;
        self.write_back(victim)?;
        self.frames.swap_remove(victim);
        self.metrics.evictions += 1;
        self.record(|| TraceEvent::BufferEvict { page_id, dirty });
        Ok(())
    }

    /// Adds a pinned frame (a slot must be free) and returns its index.
    fn insert(&mut self, page_id: PageId, data: PageData, dirty: bool) -> usize {
        let last_used = self.tick();
        self.frames.push(Frame {
            info: FrameInfo {
                page_id,
                dirty,
                pin_count: 1,
                page_lsn: 0,
            },
            last_used,
            data: Box::new(data),
        });
        self.frames.len() - 1
    }

    /// Pins a page, loading it if needed, and returns its frame index.
    fn pin(&mut self, page_id: PageId) -> Result<usize> {
        if page_id == 0 {
            return Err(GlassError::HeaderPageAccess);
        }
        if let Some(index) = self.position(page_id) {
            let last_used = self.tick();
            let frame = &mut self.frames[index];
            frame.info.pin_count = frame.info.pin_count.saturating_add(1);
            frame.last_used = last_used;
            self.metrics.hits += 1;
            self.record(|| TraceEvent::BufferHit { page_id });
            return Ok(index);
        }
        // Read before evicting so a failed read leaves the pool unchanged.
        let data = self.pager.read_page(page_id)?;
        self.record(|| TraceEvent::BufferMiss { page_id });
        self.record(|| TraceEvent::PageRead {
            page_id,
            source: "disk".to_owned(),
        });
        self.make_room()?;
        self.metrics.misses += 1;
        Ok(self.insert(page_id, data, false))
    }

    /// Pins a page and borrows it. Pair with [`Self::unpin_page`].
    pub fn fetch_page(&mut self, page_id: PageId) -> Result<&PageData> {
        let index = self.pin(page_id)?;
        Ok(&self.frames[index].data)
    }

    /// Pins a page and borrows it mutably. Does not mark it dirty by itself.
    pub fn fetch_page_mut(&mut self, page_id: PageId) -> Result<&mut PageData> {
        let index = self.pin(page_id)?;
        Ok(&mut self.frames[index].data)
    }

    /// Releases one pin, marking the page dirty if `is_dirty`.
    pub fn unpin_page(&mut self, page_id: PageId, is_dirty: bool) -> Result<()> {
        let index = self.resident(page_id)?;
        let info = &mut self.frames[index].info;
        info.pin_count = info
            .pin_count
            .checked_sub(1)
            .ok_or(GlassError::PageNotPinned(page_id))?;
        info.dirty |= is_dirty;
        Ok(())
    }

    /// Allocates a page and returns it zeroed, pinned and dirty.
    pub fn new_page(&mut self) -> Result<(PageId, &mut PageData)> {
        // A freed page may have been fetched again; its frame would go stale.
        let head = self.pager.header().freelist_head;
        if let Some(index) = self.position(head) {
            if self.frames[index].info.pin_count > 0 {
                return Err(GlassError::PagePinned(head));
            }
            self.frames.swap_remove(index);
        }
        // Make room first so that a full pool does not leak a page.
        self.make_room()?;
        let page_id = self.pager.allocate_page()?;
        let index = self.insert(page_id, [0; crate::storage::PAGE_SIZE], true);
        Ok((page_id, &mut self.frames[index].data))
    }

    /// Frees an unpinned page, discarding any cached changes.
    pub fn free_page(&mut self, page_id: PageId) -> Result<()> {
        let index = self.position(page_id);
        if index.is_some_and(|i| self.frames[i].info.pin_count > 0) {
            return Err(GlassError::PagePinned(page_id));
        }
        self.pager.free_page(page_id)?;
        if let Some(index) = index {
            self.frames.swap_remove(index);
        }
        Ok(())
    }

    /// Writes one resident page back if dirty.
    pub fn flush_page(&mut self, page_id: PageId) -> Result<()> {
        let index = self.resident(page_id)?;
        self.write_back(index)
    }

    /// Writes every dirty page (in page id order) and the header.
    pub fn flush_all(&mut self) -> Result<()> {
        self.frames.sort_by_key(|f| f.info.page_id);
        for index in 0..self.frames.len() {
            self.write_back(index)?;
        }
        self.pager.flush_header()
    }

    /// [`Self::flush_all`] followed by a durable sync.
    pub fn sync(&mut self) -> Result<()> {
        self.flush_all()?;
        self.pager.sync()
    }

    /// Installs a committed page image as a dirty, unpinned frame without
    /// reading storage. `lsn` is that of its `PAGE_WRITE` record.
    pub(crate) fn apply_committed(
        &mut self,
        page_id: PageId,
        data: &PageData,
        lsn: u64,
    ) -> Result<()> {
        if page_id == 0 {
            return Err(GlassError::HeaderPageAccess);
        }
        let index = match self.position(page_id) {
            Some(index) => {
                let last_used = self.tick();
                let frame = &mut self.frames[index];
                frame.data.copy_from_slice(data);
                frame.last_used = last_used;
                index
            }
            None => {
                self.make_room()?;
                let index = self.insert(page_id, *data, true);
                self.frames[index].info.pin_count = 0;
                index
            }
        };
        let info = &mut self.frames[index].info;
        info.dirty = true;
        info.page_lsn = lsn;
        self.record(|| TraceEvent::PageWrite {
            page_id,
            target: "ram".to_owned(),
        });
        Ok(())
    }

    /// Records that the WAL is durable up to `lsn`.
    pub(crate) fn set_synced_lsn(&mut self, lsn: u64) {
        self.synced_lsn = lsn;
    }

    /// Highest LSN known to be durable in the WAL.
    pub fn synced_lsn(&self) -> u64 {
        self.synced_lsn
    }

    /// Highest page LSN written back to storage.
    pub fn flushed_lsn(&self) -> u64 {
        self.flushed_lsn
    }

    /// Current counters.
    pub fn metrics(&self) -> BufferPoolMetrics {
        self.metrics
    }

    /// Number of frames the pool may hold.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Resident frames, from least to most recently used.
    pub fn frames_lru_order(&self) -> Vec<FrameInfo> {
        let mut frames: Vec<&Frame> = self.frames.iter().collect();
        frames.sort_by_key(|f| f.last_used);
        frames.into_iter().map(|f| f.info).collect()
    }

    /// Read access to the pager.
    pub fn pager(&self) -> &Pager<S> {
        &self.pager
    }

    /// Mutable access to the pager. Bypasses the cache.
    pub fn pager_mut(&mut self) -> &mut Pager<S> {
        &mut self.pager
    }

    /// Releases the pager, dropping cached pages. Call [`Self::flush_all`] or
    /// [`Self::sync`] first to keep dirty pages.
    pub fn into_pager(self) -> Pager<S> {
        self.pager
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DbConfig;
    use crate::storage::{MemoryBackend, PAGE_SIZE};

    /// Memory backend whose writes can be made to fail.
    #[derive(Default)]
    struct FlakyBackend {
        inner: MemoryBackend,
        fail_writes: bool,
    }

    impl StorageBackend for FlakyBackend {
        fn read_page(&mut self, page_id: PageId, buf: &mut PageData) -> Result<()> {
            self.inner.read_page(page_id, buf)
        }
        fn write_page(&mut self, page_id: PageId, data: &PageData) -> Result<()> {
            if self.fail_writes {
                return Err(GlassError::Io("injected".to_owned()));
            }
            self.inner.write_page(page_id, data)
        }
        fn sync(&mut self) -> Result<()> {
            self.inner.sync()
        }
        fn page_count(&self) -> u32 {
            self.inner.page_count()
        }
        fn truncate(&mut self, page_count: u32) -> Result<()> {
            self.inner.truncate(page_count)
        }
    }

    /// Pool over a database that already has pages `1..=pages`.
    fn pool(capacity: usize, pages: u32) -> BufferPool<FlakyBackend> {
        let mut pager = Pager::open(FlakyBackend::default(), &DbConfig::didactic()).unwrap();
        for _ in 0..pages {
            pager.allocate_page().unwrap();
        }
        BufferPool::new(pager, capacity).unwrap()
    }

    fn touch(pool: &mut BufferPool<FlakyBackend>, id: PageId) {
        pool.fetch_page(id).unwrap();
        pool.unpin_page(id, false).unwrap();
    }

    fn resident(pool: &BufferPool<FlakyBackend>) -> Vec<PageId> {
        pool.frames_lru_order().iter().map(|f| f.page_id).collect()
    }

    #[test]
    fn rejects_zero_capacity() {
        let pager = Pager::open(MemoryBackend::new(), &DbConfig::didactic()).unwrap();
        assert!(matches!(
            BufferPool::new(pager, 0),
            Err(GlassError::InvalidConfig(_))
        ));
    }

    #[test]
    fn counts_hits_and_misses() {
        let mut pool = pool(2, 2);
        touch(&mut pool, 1);
        touch(&mut pool, 1);
        touch(&mut pool, 2);
        let expected = BufferPoolMetrics {
            hits: 1,
            misses: 2,
            evictions: 0,
        };
        assert_eq!(pool.metrics(), expected);
    }

    #[test]
    fn evicts_in_exact_lru_order() {
        let mut pool = pool(3, 5);
        for id in [1, 2, 3, 1] {
            touch(&mut pool, id);
        }
        assert_eq!(resident(&pool), [2, 3, 1]);
        touch(&mut pool, 4);
        assert_eq!(resident(&pool), [3, 1, 4]);
        touch(&mut pool, 5);
        assert_eq!(resident(&pool), [1, 4, 5]);
        assert_eq!(pool.metrics().evictions, 2);
    }

    #[test]
    fn unpin_does_not_change_recency() {
        let mut pool = pool(2, 3);
        pool.fetch_page(1).unwrap();
        touch(&mut pool, 2);
        pool.unpin_page(1, false).unwrap();
        touch(&mut pool, 3);
        assert_eq!(resident(&pool), [2, 3]);
    }

    #[test]
    fn eviction_flushes_dirty_page() {
        let mut pool = pool(1, 2);
        pool.fetch_page_mut(1).unwrap()[100] = 42;
        pool.unpin_page(1, true).unwrap();
        assert_eq!(pool.pager_mut().read_page(1).unwrap()[100], 0);
        touch(&mut pool, 2);
        assert_eq!(pool.pager_mut().read_page(1).unwrap()[100], 42);
        assert_eq!(pool.fetch_page(1).unwrap()[100], 42);
    }

    #[test]
    fn failed_eviction_write_keeps_the_dirty_frame() {
        let mut pool = pool(1, 2);
        pool.fetch_page_mut(1).unwrap()[100] = 42;
        pool.unpin_page(1, true).unwrap();
        pool.pager_mut().storage_mut().fail_writes = true;
        assert!(matches!(pool.fetch_page(2), Err(GlassError::Io(_))));
        let frame = pool.frames_lru_order()[0];
        assert_eq!((frame.page_id, frame.dirty), (1, true));
        assert_eq!(pool.metrics().evictions, 0);
        pool.pager_mut().storage_mut().fail_writes = false;
        pool.flush_page(1).unwrap();
        assert_eq!(pool.pager_mut().read_page(1).unwrap()[100], 42);
    }

    #[test]
    fn failed_read_leaves_pool_unchanged() {
        let mut pool = pool(1, 1);
        touch(&mut pool, 1);
        assert!(matches!(
            pool.fetch_page(9),
            Err(GlassError::PageOutOfBounds { .. })
        ));
        assert_eq!(resident(&pool), [1]);
    }

    #[test]
    fn flush_all_writes_dirty_pages_and_header() {
        let mut pool = pool(3, 2);
        for id in [1, 2] {
            pool.fetch_page_mut(id).unwrap()[50] = id as u8 + 10;
            pool.unpin_page(id, true).unwrap();
        }
        let mut header = pool.pager_mut().read_page(0).unwrap();
        header[16] = 0xFF;
        pool.pager_mut()
            .storage_mut()
            .write_page(0, &header)
            .unwrap();

        pool.sync().unwrap();
        assert!(pool.frames_lru_order().iter().all(|f| !f.dirty));
        let mut pager = pool.into_pager();
        assert_eq!(pager.read_page(0).unwrap()[16], 3);
        assert_eq!(pager.read_page(1).unwrap()[50], 11);
        assert_eq!(pager.read_page(2).unwrap()[50], 12);
    }

    #[test]
    fn full_of_pinned_frames() {
        let mut pool = pool(2, 3);
        pool.fetch_page(1).unwrap();
        pool.fetch_page(2).unwrap();
        assert!(matches!(
            pool.fetch_page(3),
            Err(GlassError::BufferPoolFull)
        ));
        assert!(matches!(pool.new_page(), Err(GlassError::BufferPoolFull)));
        assert_eq!(pool.pager().header().page_count, 4);
        pool.unpin_page(2, false).unwrap();
        pool.fetch_page(3).unwrap();
    }

    #[test]
    fn full_pool_does_not_consume_freelist() {
        let mut pool = pool(1, 2);
        pool.free_page(2).unwrap();
        pool.fetch_page(1).unwrap();
        assert!(matches!(pool.new_page(), Err(GlassError::BufferPoolFull)));
        assert_eq!(pool.pager().header().freelist_head, 2);
    }

    #[test]
    fn pins_are_counted_and_unpin_is_validated() {
        let mut pool = pool(2, 1);
        pool.fetch_page(1).unwrap();
        pool.fetch_page(1).unwrap();
        pool.unpin_page(1, true).unwrap();
        pool.unpin_page(1, false).unwrap();
        let frame = pool.frames_lru_order()[0];
        assert_eq!((frame.pin_count, frame.dirty), (0, true));
        assert!(matches!(
            pool.unpin_page(1, false),
            Err(GlassError::PageNotPinned(1))
        ));
        assert!(matches!(
            pool.unpin_page(9, false),
            Err(GlassError::PageNotInPool(9))
        ));
    }

    #[test]
    fn header_page_is_never_cached() {
        let mut pool = pool(2, 0);
        assert!(matches!(
            pool.fetch_page(0),
            Err(GlassError::HeaderPageAccess)
        ));
        assert!(matches!(
            pool.fetch_page_mut(0),
            Err(GlassError::HeaderPageAccess)
        ));
        assert!(pool.unpin_page(0, true).is_err());
        assert!(pool.flush_page(0).is_err());
        assert!(pool.free_page(0).is_err());
    }

    #[test]
    fn new_page_then_free_page() {
        let mut pool = pool(2, 0);
        let (id, data) = pool.new_page().unwrap();
        data[0] = 2;
        assert_eq!(id, 1);
        assert_eq!(pool.metrics(), BufferPoolMetrics::default());
        let frame = pool.frames_lru_order()[0];
        assert_eq!((frame.pin_count, frame.dirty), (1, true));
        assert!(matches!(pool.free_page(id), Err(GlassError::PagePinned(1))));
        pool.unpin_page(id, false).unwrap();
        pool.free_page(id).unwrap();
        assert!(pool.frames_lru_order().is_empty());
        assert!(pool.free_page(id).is_err());

        let (reused, data) = pool.new_page().unwrap();
        assert_eq!(reused, id);
        assert_eq!(*data, [0; PAGE_SIZE]);
    }

    #[test]
    fn dirty_page_waits_for_its_wal_record_to_be_synced() {
        let mut pool = pool(1, 2);
        pool.set_synced_lsn(4);
        pool.apply_committed(1, &[7; PAGE_SIZE], 5).unwrap();
        assert!(matches!(
            pool.flush_page(1),
            Err(GlassError::WalRuleViolation {
                page_id: 1,
                page_lsn: 5,
                synced_lsn: 4
            })
        ));
        // Eviction is refused for the same reason and keeps the frame.
        assert!(matches!(
            pool.fetch_page(2),
            Err(GlassError::WalRuleViolation { .. })
        ));
        assert_eq!(resident(&pool), [1]);
        assert_eq!(pool.pager_mut().read_page(1).unwrap(), [0; PAGE_SIZE]);

        pool.set_synced_lsn(5);
        touch(&mut pool, 2);
        assert_eq!(pool.pager_mut().read_page(1).unwrap(), [7; PAGE_SIZE]);
        assert_eq!(pool.flushed_lsn(), 5);
    }

    #[test]
    fn new_page_replaces_a_cached_free_page() {
        let mut pool = pool(2, 1);
        pool.free_page(1).unwrap();
        pool.fetch_page(1).unwrap();
        assert!(matches!(pool.new_page(), Err(GlassError::PagePinned(1))));
        pool.unpin_page(1, false).unwrap();
        let (id, data) = pool.new_page().unwrap();
        assert_eq!((id, data[0]), (1, 0));
        assert_eq!(resident(&pool), [1]);
    }
}
