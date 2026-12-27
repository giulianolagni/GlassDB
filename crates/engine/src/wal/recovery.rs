//! Redo recovery: brings the database file up to date with the log.
//!
//! # Limit
//! The log only redoes. A torn or damaged tail drops its transaction cleanly
//! as long as none of that transaction's pages reached the database file,
//! which holds for any interrupted write: pages are written back only after
//! the log is synced. If bytes that were already synced rot later, pages of
//! the dropped transaction may have been evicted to the file and cannot be
//! undone.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::backend::WalBackend;
use super::frame::{WalFrame, WalRecordType};
use super::manager::WalManager;
use crate::error::Result;
use crate::pager::DatabaseHeader;
use crate::storage::{PageData, PageId, StorageBackend, PAGE_SIZE};
use crate::trace::TraceEvent;

/// What recovery did while opening a database.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryReport {
    /// Committed transactions whose pages were reapplied.
    pub replayed_txs: Vec<u64>,
    /// Page images written to the database file.
    pub replayed_pages: usize,
    /// Transactions without `COMMIT`, or rolled back.
    pub discarded_txs: Vec<u64>,
    /// Bytes removed from the end of the log.
    pub truncated_bytes: usize,
    /// Whether the log ended in a truncated or damaged frame.
    pub corrupt_tail_detected: bool,
    /// Highest LSN known, from the log or the last checkpoint.
    pub last_lsn: u64,
    /// LSN of the last checkpoint recorded in page 0.
    pub last_checkpoint_lsn: u64,
}

fn read_header<S: StorageBackend>(storage: &mut S) -> Result<DatabaseHeader> {
    let mut page = [0; PAGE_SIZE];
    storage.read_page(0, &mut page)?;
    DatabaseHeader::decode(&page)
}

/// Grows the storage to at least `page_count` pages. Never shrinks it.
fn grow<S: StorageBackend>(storage: &mut S, page_count: u32) -> Result<()> {
    if page_count > storage.page_count() {
        storage.truncate(page_count)?;
    }
    Ok(())
}

fn replay<S: StorageBackend>(storage: &mut S, page_id: PageId, data: &PageData) -> Result<()> {
    grow(storage, page_id.saturating_add(1))?;
    storage.write_page(page_id, data)
}

/// Replays committed transactions into `storage`, which must already have a
/// page 0, and drops a damaged log tail.
pub(crate) fn recover<S: StorageBackend, W: WalBackend>(
    storage: &mut S,
    wal: &mut WalManager<W>,
) -> Result<RecoveryReport> {
    // Fails, before anything is modified, on a file that is not a database.
    let checkpoint_lsn = read_header(storage)?.last_checkpoint_lsn;

    let scan = wal.read_frames()?;
    wal.trace().record_with(|| TraceEvent::RecoveryStart {
        wal_frames: scan.frames.len(),
        last_checkpoint_lsn: checkpoint_lsn,
    });
    let damaged = if scan.has_corrupt_tail() {
        let tail = wal.read_from(scan.valid_len)?;
        wal.truncate(scan.valid_len)?;
        Some(tail)
    } else {
        None
    };
    // The frames may only be in an OS cache: they must be durable before any
    // of their pages reaches the database file.
    wal.sync()?;

    let ids_with = |wanted: fn(&WalFrame) -> bool| -> BTreeSet<u64> {
        scan.frames
            .iter()
            .filter(|f| wanted(f))
            .map(|f| f.tx_id)
            .collect()
    };
    let seen = ids_with(|f| f.record_type != WalRecordType::Checkpoint);
    let committed = ids_with(|f| f.record_type == WalRecordType::Commit);
    let rolled_back = ids_with(|f| f.record_type == WalRecordType::Rollback);
    // Commits at or before the checkpoint are already in the database file.
    let to_replay: BTreeSet<u64> = scan
        .frames
        .iter()
        .filter(|f| f.record_type == WalRecordType::Commit && f.lsn > checkpoint_lsn)
        .map(|f| f.tx_id)
        .filter(|id| !rolled_back.contains(id))
        .collect();

    let mut replayed_pages = 0;
    for frame in &scan.frames {
        if frame.record_type != WalRecordType::PageWrite || !to_replay.contains(&frame.tx_id) {
            continue;
        }
        let mut page = [0; PAGE_SIZE];
        page.copy_from_slice(&frame.payload);
        replay(storage, frame.page_id, &page)?;
        replayed_pages += 1;
        wal.trace().record_with(|| TraceEvent::RecoveryReplay {
            lsn: frame.lsn,
            tx_id: frame.tx_id,
            page_id: frame.page_id,
        });
    }
    if replayed_pages > 0 {
        let page_count = read_header(storage)?.page_count;
        grow(storage, page_count)?;
        storage.sync()?;
    }

    let last_lsn = scan
        .frames
        .last()
        .map_or(checkpoint_lsn, |f| f.lsn.max(checkpoint_lsn));
    // After a checkpoint emptied the log, ids restart above every earlier one:
    // each transaction used at least one LSN.
    let next_tx_id = seen.last().copied().unwrap_or(checkpoint_lsn) + 1;
    wal.resume(&scan.frames, last_lsn, next_tx_id);
    if let Some(tail) = &damaged {
        wal.remember_damaged(scan.valid_len, tail);
    }

    let discarded_txs: Vec<u64> = seen
        .into_iter()
        .filter(|id| !committed.contains(id) || rolled_back.contains(id))
        .collect();
    for &tx_id in &discarded_txs {
        let reason = if rolled_back.contains(&tx_id) {
            "rolled back"
        } else if damaged.is_some() {
            "no valid COMMIT record: the log has a damaged tail"
        } else {
            "no COMMIT record in the log"
        };
        wal.trace().record_with(|| TraceEvent::RecoveryDiscard {
            tx_id,
            reason: reason.to_owned(),
        });
    }

    Ok(RecoveryReport {
        replayed_txs: to_replay.into_iter().collect(),
        replayed_pages,
        discarded_txs,
        truncated_bytes: damaged.as_ref().map_or(0, Vec::len),
        corrupt_tail_detected: damaged.is_some(),
        last_lsn,
        last_checkpoint_lsn: checkpoint_lsn,
    })
}
