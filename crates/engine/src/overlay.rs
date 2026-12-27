//! The private view a transaction works on.
//!
//! [`Overlay`] is a [`StorageBackend`] layered over the committed state: the
//! shared buffer pool below, the transaction's staged pages above, and the
//! writes of the operation in progress on top. The B+Tree runs on a throwaway
//! pool over it, so nothing uncommitted reaches the shared pool or the
//! database file, and a failed operation leaves no trace.

use std::collections::BTreeMap;

use crate::buffer_pool::BufferPool;
use crate::error::{GlassError, Result};
use crate::pager::{DatabaseHeader, Pager};
use crate::storage::{PageData, PageId, StorageBackend, PAGE_SIZE};
use crate::trace::TraceEvent;

/// Page images not yet committed, page 0 excluded.
pub(crate) type StagedPages = BTreeMap<PageId, Box<PageData>>;

pub(crate) struct Overlay<'a, S: StorageBackend> {
    base: &'a mut BufferPool<S>,
    staged: &'a StagedPages,
    written: StagedPages,
    header: DatabaseHeader,
    page_count: u32,
}

impl<S: StorageBackend> Overlay<'_, S> {
    fn check_bounds(&self, page_id: PageId, limit: u32) -> Result<()> {
        if page_id < limit {
            Ok(())
        } else {
            Err(GlassError::PageOutOfBounds {
                page_id,
                page_count: self.page_count,
            })
        }
    }
}

impl<S: StorageBackend> StorageBackend for Overlay<'_, S> {
    fn read_page(&mut self, page_id: PageId, buf: &mut PageData) -> Result<()> {
        self.check_bounds(page_id, self.page_count)?;
        if page_id == 0 {
            // The reserved area comes from the committed page 0.
            *buf = self.base.pager_mut().read_page(0)?;
            self.header.encode_into(buf);
        } else if let Some(page) = self
            .written
            .get(&page_id)
            .or_else(|| self.staged.get(&page_id))
        {
            buf.copy_from_slice(&page[..]);
            self.base.trace().record_with(|| TraceEvent::PageRead {
                page_id,
                source: "tx".to_owned(),
            });
        } else {
            // Through the pool: committed pages may not be in storage yet.
            buf.copy_from_slice(self.base.fetch_page(page_id)?);
            self.base.unpin_page(page_id, false)?;
        }
        Ok(())
    }

    fn write_page(&mut self, page_id: PageId, data: &PageData) -> Result<()> {
        // Writing one past the end appends.
        self.check_bounds(page_id, self.page_count.saturating_add(1))?;
        if page_id == 0 {
            self.header = DatabaseHeader::decode(data)?;
            return Ok(());
        }
        self.written.insert(page_id, Box::new(*data));
        if page_id == self.page_count {
            self.page_count += 1;
        }
        Ok(())
    }

    fn sync(&mut self) -> Result<()> {
        Ok(())
    }

    fn page_count(&self) -> u32 {
        self.page_count
    }

    fn truncate(&mut self, page_count: u32) -> Result<()> {
        for page_id in self.page_count..page_count {
            self.written.insert(page_id, Box::new([0; PAGE_SIZE]));
        }
        self.written.retain(|&page_id, _| page_id < page_count);
        self.page_count = page_count;
        Ok(())
    }
}

/// Runs `operation` against the transaction's view. Its writes join `staged`
/// and `header` only if it succeeds.
pub(crate) fn run<S: StorageBackend, T>(
    base: &mut BufferPool<S>,
    staged: &mut StagedPages,
    header: &mut DatabaseHeader,
    capacity: usize,
    operation: impl FnOnce(&mut BufferPool<Overlay<'_, S>>) -> Result<T>,
) -> Result<T> {
    let trace = base.trace().clone();
    let overlay = Overlay {
        base,
        staged,
        written: StagedPages::new(),
        header: *header,
        page_count: header.page_count,
    };
    let mut pool = BufferPool::new(Pager::attach(overlay, *header), capacity)?;
    pool.set_trace(trace, false);
    let output = operation(&mut pool)?;
    pool.flush_all()?;
    let pager = pool.into_pager();
    let new_header = *pager.header();
    let written = pager.into_storage().written;
    staged.extend(written);
    *header = new_header;
    Ok(output)
}
