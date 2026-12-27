//! Transactional database: buffer pool, WAL, B+Tree and fault injection.
//!
//! # Protocol (NO-STEAL, redo-only)
//! Changes of an open transaction live in memory only. `commit` logs the image
//! of every changed page (page 0 included), then `COMMIT`, syncs the log and
//! only then hands the pages to the buffer pool, which writes them back when it
//! evicts them or at a checkpoint. The new header stays in memory: page 0 is
//! written only by a checkpoint.
//! A crash at any point either replays the whole transaction or none of it.
//!
//! # Failures
//! If something fails before the commit record is durable, the log is cut back
//! and the transaction is gone. If it fails afterwards, the transaction is
//! committed but memory may be stale: the database is *poisoned* and every
//! operation fails until it is reopened.

use crate::btree::{assert_tree_invariants, BTree};
use crate::buffer_pool::BufferPool;
use crate::config::DbConfig;
use crate::error::{GlassError, Result};
use crate::overlay::{self, Overlay, StagedPages};
use crate::pager::{initialize_storage, DatabaseHeader, Pager};
use crate::storage::{PageData, PageId, StorageBackend};
use crate::wal::{
    recover, FaultInjector, FaultPoint, RecoveryReport, WalBackend, WalManager, WalRecordType,
};

/// The open transaction.
#[derive(Debug)]
struct Transaction {
    id: u64,
    /// Log length before its `BEGIN`.
    wal_start: u64,
    /// Shadow of the database header.
    header: DatabaseHeader,
    /// Shadow pages.
    staged: StagedPages,
}

/// What `commit` wrote to the log, needed to apply it.
struct Logged {
    /// LSN of each staged page, in the order of the staging map.
    page_lsns: Vec<(PageId, u64)>,
}

/// A transactional key-value database.
#[derive(Debug)]
pub struct Database<S: StorageBackend, W: WalBackend> {
    pool: BufferPool<S>,
    wal: WalManager<W>,
    capacity: usize,
    transaction: Option<Transaction>,
    faults: FaultInjector,
    poisoned: Option<String>,
    recovery: Option<RecoveryReport>,
}

impl<S: StorageBackend, W: WalBackend> Database<S, W> {
    /// Opens a database, running recovery from its log. An empty storage is
    /// initialised first.
    pub fn open(mut storage: S, wal: W, config: DbConfig) -> Result<Self> {
        config.validate()?;
        if storage.page_count() == 0 {
            initialize_storage(&mut storage, &config)?;
        }
        let mut wal = WalManager::new(wal);
        let report = recover(&mut storage, &mut wal)?;
        let pager = Pager::open(storage, &config)?;
        let mut pool = BufferPool::new(pager, config.buffer_pool_capacity)?;
        pool.set_synced_lsn(wal.last_synced_lsn());
        Ok(Self {
            pool,
            wal,
            capacity: config.buffer_pool_capacity,
            transaction: None,
            faults: FaultInjector::default(),
            poisoned: None,
            recovery: Some(report),
        })
    }

    /// Same as [`Self::open`]: reopening is how a crash is recovered from.
    pub fn recover(storage: S, wal: W, config: DbConfig) -> Result<Self> {
        Self::open(storage, wal, config)
    }

    /// Drops everything held in RAM, without flushing, and returns what is on
    /// "disk".
    pub fn into_backends(self) -> (S, W) {
        (
            self.pool.into_pager().into_storage(),
            self.wal.into_backend(),
        )
    }

    /// An instant power failure: [`Self::into_backends`] under its other name.
    pub fn simulate_crash(self) -> (S, W) {
        self.into_backends()
    }

    fn ensure_usable(&self) -> Result<()> {
        match &self.poisoned {
            Some(reason) => Err(GlassError::Poisoned(reason.clone())),
            None => Ok(()),
        }
    }

    fn poison(&mut self, reason: impl std::fmt::Display) {
        self.transaction = None;
        self.poisoned = Some(reason.to_string());
    }

    /// Loses RAM at a fault point.
    fn crash<T>(&mut self, point: FaultPoint) -> Result<T> {
        let what = format!("{point:?}");
        self.poison(format!("simulated crash at {what}"));
        Err(GlassError::SimulatedCrash(what))
    }

    /// Whether a transaction is open.
    pub fn in_transaction(&self) -> bool {
        self.transaction.is_some()
    }

    /// Starts a transaction and returns its id.
    pub fn begin(&mut self) -> Result<u64> {
        self.ensure_usable()?;
        if self.transaction.is_some() {
            return Err(GlassError::ActiveTransaction);
        }
        let id = self.wal.next_tx_id();
        let wal_start = self.wal.len();
        self.wal.append_frame(id, WalRecordType::Begin, 0, &[])?;
        self.transaction = Some(Transaction {
            id,
            wal_start,
            header: *self.pool.pager().header(),
            staged: StagedPages::new(),
        });
        Ok(id)
    }

    /// Makes the open transaction durable and visible.
    ///
    /// If it returns an error and the database stays usable, the transaction
    /// was discarded. If the database is left poisoned, the outcome is decided
    /// by the log and known only after reopening (all of it or nothing).
    pub fn commit(&mut self) -> Result<()> {
        self.ensure_usable()?;
        let transaction = self
            .transaction
            .take()
            .ok_or(GlassError::NoActiveTransaction)?;

        let logged = match self.log_commit(&transaction) {
            Ok(logged) => logged,
            Err(error) => {
                // Unless the power is out, erase the transaction: a `COMMIT`
                // left behind could be replayed although we report failure.
                if self.poisoned.is_none() {
                    let undone = self.wal.truncate(transaction.wal_start);
                    if let Err(failure) = undone.and_then(|()| self.wal.sync()) {
                        self.poison(format!("could not undo a failed commit: {failure}"));
                    }
                }
                return Err(error);
            }
        };
        self.pool.set_synced_lsn(self.wal.last_synced_lsn());

        if self.faults.fire(FaultPoint::AfterCommitSyncBeforeDbFlush) {
            return self.crash(FaultPoint::AfterCommitSyncBeforeDbFlush);
        }
        if let Err(error) = self.apply(&transaction, &logged) {
            self.poison(format!("could not apply a committed transaction: {error}"));
            return Err(error);
        }
        Ok(())
    }

    /// Writes the transaction to the log and syncs it.
    fn log_commit(&mut self, transaction: &Transaction) -> Result<Logged> {
        let current = *self.pool.pager().header();
        let header_page = if transaction.header == current {
            None
        } else {
            let mut page = self.pool.pager_mut().read_page(0)?;
            transaction.header.encode_into(&mut page);
            Some(page)
        };
        let pages: Vec<(PageId, &PageData)> = transaction
            .staged
            .iter()
            .map(|(&id, page)| (id, &**page))
            .chain(header_page.iter().map(|page| (0, page)))
            .collect();

        // A split or merge allocates or frees pages and rewrites several.
        let restructures = header_page.is_some() && transaction.staged.len() >= 2;
        let cut =
            (restructures && self.faults.fire(FaultPoint::MidSplit)).then_some(pages.len() / 2);

        let mut page_lsns = Vec::with_capacity(transaction.staged.len());
        for &(page_id, data) in &pages[..cut.unwrap_or(pages.len())] {
            let lsn =
                self.wal
                    .append_frame(transaction.id, WalRecordType::PageWrite, page_id, data)?;
            if page_id != 0 {
                page_lsns.push((page_id, lsn));
            }
        }
        if cut.is_some() {
            return self.crash(FaultPoint::MidSplit);
        }
        if self.faults.fire(FaultPoint::BeforeCommitSync) {
            return self.crash(FaultPoint::BeforeCommitSync);
        }

        let commit_start = self.wal.len();
        self.wal
            .append_frame(transaction.id, WalRecordType::Commit, 0, &[])?;
        let damage = self.faults.tail_damage();
        if self.faults.fire(FaultPoint::CorruptWalTail) {
            self.wal.damage_tail(commit_start, damage)?;
            return self.crash(FaultPoint::CorruptWalTail);
        }
        self.wal.sync()?;
        Ok(Logged { page_lsns })
    }

    /// Hands durably logged pages to the pager and the buffer pool.
    fn apply(&mut self, transaction: &Transaction, logged: &Logged) -> Result<()> {
        // The header first: evictions check page ids against it.
        self.pool.pager_mut().adopt_header(transaction.header);
        for &(page_id, lsn) in &logged.page_lsns {
            if let Some(page) = transaction.staged.get(&page_id) {
                self.pool.apply_committed(page_id, page, lsn)?;
            }
        }
        Ok(())
    }

    /// Discards the open transaction. The database file and the buffer pool
    /// were never touched by it.
    pub fn rollback(&mut self) -> Result<()> {
        self.ensure_usable()?;
        let transaction = self
            .transaction
            .take()
            .ok_or(GlassError::NoActiveTransaction)?;
        // Without a `COMMIT` recovery discards it anyway, so a failure to log
        // the `ROLLBACK` cannot resurrect anything.
        self.wal
            .append_frame(transaction.id, WalRecordType::Rollback, 0, &[])?;
        self.wal.sync()?;
        self.pool.set_synced_lsn(self.wal.last_synced_lsn());
        Ok(())
    }

    /// Runs `operation` in the open transaction, or in one of its own.
    fn write<T>(
        &mut self,
        operation: impl FnOnce(&mut BufferPool<Overlay<'_, S>>) -> Result<T>,
    ) -> Result<T> {
        self.ensure_usable()?;
        let autocommit = self.transaction.is_none();
        if autocommit {
            self.begin()?;
        }
        let result = self.in_overlay(operation);
        if !autocommit {
            return result;
        }
        match result {
            Ok(output) => {
                self.commit()?;
                Ok(output)
            }
            Err(error) => {
                // The operation's error is the one worth reporting.
                let _ = self.rollback();
                Err(error)
            }
        }
    }

    fn in_overlay<T>(
        &mut self,
        operation: impl FnOnce(&mut BufferPool<Overlay<'_, S>>) -> Result<T>,
    ) -> Result<T> {
        let transaction = self
            .transaction
            .as_mut()
            .ok_or(GlassError::NoActiveTransaction)?;
        overlay::run(
            &mut self.pool,
            &mut transaction.staged,
            &mut transaction.header,
            self.capacity,
            operation,
        )
    }

    /// Inserts or replaces, returning the previous value.
    pub fn insert(&mut self, key: i64, value: Vec<u8>) -> Result<Option<Vec<u8>>> {
        self.write(|pool| BTree::insert(pool, key, value))
    }

    /// Removes `key`, returning its value.
    pub fn delete(&mut self, key: i64) -> Result<Option<Vec<u8>>> {
        self.write(|pool| BTree::delete(pool, key))
    }

    /// Returns the value under `key`, seeing the open transaction's writes.
    pub fn get(&mut self, key: i64) -> Result<Option<Vec<u8>>> {
        self.ensure_usable()?;
        if self.transaction.is_some() {
            self.in_overlay(|pool| BTree::get(pool, key))
        } else {
            BTree::get(&mut self.pool, key)
        }
    }

    /// Entries with `start <= key <= end`, seeing the open transaction's writes.
    pub fn range_scan(&mut self, start: i64, end: i64) -> Result<Vec<(i64, Vec<u8>)>> {
        self.ensure_usable()?;
        if self.transaction.is_some() {
            self.in_overlay(|pool| BTree::range_scan(pool, start, end))
        } else {
            BTree::range_scan(&mut self.pool, start, end)
        }
    }

    /// Every entry in key order, seeing the open transaction's writes.
    pub fn scan_all(&mut self) -> Result<Vec<(i64, Vec<u8>)>> {
        self.range_scan(i64::MIN, i64::MAX)
    }

    /// Checks every structural invariant of the tree (of the open
    /// transaction's view, if there is one).
    // The suggested function path is not general enough over the overlay's
    // lifetime, so the closure has to stay.
    #[allow(clippy::redundant_closure)]
    pub fn assert_tree_invariants(&mut self) -> Result<()> {
        self.ensure_usable()?;
        if self.transaction.is_some() {
            self.in_overlay(|pool| assert_tree_invariants(pool))
        } else {
            assert_tree_invariants(&mut self.pool)
        }
    }

    /// Writes everything committed to the database file and empties the log.
    ///
    /// Fails with [`GlassError::ActiveTransaction`] while a transaction is
    /// open. Any other failure poisons the database: after a failed `fsync`
    /// the log is the only trustworthy copy and must not be truncated.
    pub fn checkpoint(&mut self) -> Result<()> {
        self.ensure_usable()?;
        if self.transaction.is_some() {
            return Err(GlassError::ActiveTransaction);
        }
        let result = self.try_checkpoint();
        if let Err(error) = &result {
            self.poison(format!("checkpoint failed: {error}"));
        }
        result
    }

    fn try_checkpoint(&mut self) -> Result<()> {
        // Pages first: page 0 must not claim a checkpoint before they are
        // durable, or recovery would skip their log records.
        self.pool.sync()?;
        let lsn = self.wal.next_lsn();
        self.pool.pager_mut().set_last_checkpoint_lsn(lsn)?;
        self.pool.pager_mut().sync()?;
        self.wal
            .append_frame(0, WalRecordType::Checkpoint, 0, &[])?;
        self.wal.sync()?;
        self.pool.set_synced_lsn(self.wal.last_synced_lsn());
        self.wal.truncate_after_checkpoint()
    }

    /// What recovery did when this database was opened.
    pub fn last_recovery_report(&self) -> Option<&RecoveryReport> {
        self.recovery.as_ref()
    }

    /// The write-ahead log.
    pub fn wal(&self) -> &WalManager<W> {
        &self.wal
    }

    /// The shared buffer pool, holding committed pages.
    pub fn pool(&self) -> &BufferPool<S> {
        &self.pool
    }

    /// Mutable access to the pool, for inspection and tests. Changes made
    /// through it bypass the WAL and transactions.
    pub fn pool_mut(&mut self) -> &mut BufferPool<S> {
        &mut self.pool
    }

    /// Arms simulated power failures.
    pub fn fault_injector_mut(&mut self) -> &mut FaultInjector {
        &mut self.faults
    }
}
