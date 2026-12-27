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
//! operation fails until it is recovered, by [`Database::recover`] or by
//! reopening it.

use crate::btree::{assert_tree_invariants, BTree};
use crate::buffer_pool::BufferPool;
use crate::catalog::TableSchema;
use crate::config::DbConfig;
use crate::error::{GlassError, Result};
use crate::overlay::{self, Overlay, StagedPages};
use crate::pager::{initialize_storage, DatabaseHeader, Pager};
use crate::sql::{self, QueryResult};
use crate::storage::{PageData, PageId, StorageBackend, PAGE_SIZE};
use crate::trace::{TraceCollector, TraceEvent};
use crate::wal::{
    recover, FaultInjector, FaultPoint, RecoveryReport, WalBackend, WalManager, WalRecordType,
};

/// The open transaction.
#[derive(Debug)]
pub(crate) struct Transaction {
    pub(crate) id: u64,
    /// Log length before its `BEGIN`.
    wal_start: u64,
    /// Shadow of the database header.
    pub(crate) header: DatabaseHeader,
    /// Shadow of the catalog.
    pub(crate) catalog: Option<TableSchema>,
    /// Shadow pages.
    pub(crate) staged: StagedPages,
}

/// What `commit` wrote to the log, needed to apply it.
struct Logged {
    /// Page images logged, page 0 included.
    pages: usize,
    /// LSN of each staged page, in the order of the staging map.
    page_lsns: Vec<(PageId, u64)>,
}

/// A transactional key-value database.
#[derive(Debug)]
pub struct Database<S: StorageBackend, W: WalBackend> {
    pub(crate) pool: BufferPool<S>,
    pub(crate) wal: WalManager<W>,
    capacity: usize,
    pub(crate) transaction: Option<Transaction>,
    faults: FaultInjector,
    poisoned: Option<String>,
    /// RAM was lost by [`Self::simulate_crash`] and not yet recovered.
    pub(crate) crashed: bool,
    recovery: Option<RecoveryReport>,
    trace: TraceCollector,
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
        let trace = TraceCollector::new();
        pool.set_trace(trace.clone(), true);
        wal.set_trace(trace.clone());
        Ok(Self {
            pool,
            wal,
            capacity: config.buffer_pool_capacity,
            transaction: None,
            faults: FaultInjector::default(),
            poisoned: None,
            crashed: false,
            recovery: Some(report),
            trace,
        })
    }

    /// Drops everything held in RAM, without flushing, and returns what is on
    /// "disk".
    pub fn into_backends(self) -> (S, W) {
        (
            self.pool.into_pager().into_storage(),
            self.wal.into_backend(),
        )
    }

    /// Runs one SQL statement.
    ///
    /// The events it emitted come with the result; after an error they are
    /// available from [`Self::last_events`].
    pub fn execute(&mut self, sql: &str) -> Result<QueryResult> {
        self.trace.start();
        let result = sql::execute(self, sql);
        self.trace.stop();
        result.map(|mut result| {
            result.events = self.trace.events();
            result
        })
    }

    pub(crate) fn record(&self, make: impl FnOnce() -> TraceEvent) {
        self.trace.record_with(make);
    }

    /// Events of the last [`Self::execute`], [`Self::simulate_crash`] or
    /// [`Self::recover`], successful or not.
    pub fn last_events(&self) -> Vec<TraceEvent> {
        self.trace.events()
    }

    /// The table, as seen by the open transaction if there is one.
    pub fn schema(&self) -> Option<&TableSchema> {
        match &self.transaction {
            Some(transaction) => transaction.catalog.as_ref(),
            None => self.pool.pager().catalog(),
        }
    }

    /// Whether RAM was lost and [`Self::recover`] is needed.
    pub fn is_crashed(&self) -> bool {
        self.crashed
    }

    /// The header, as seen by the open transaction if there is one.
    pub(crate) fn current_header(&self) -> DatabaseHeader {
        self.transaction
            .as_ref()
            .map_or(*self.pool.pager().header(), |t| t.header)
    }

    /// Reads a page from storage, `None` if the storage does not reach it.
    pub(crate) fn disk_page(&mut self, page_id: PageId) -> Result<Option<PageData>> {
        let storage = self.pool.pager_mut().storage_mut();
        if page_id >= storage.page_count() {
            return Ok(None);
        }
        let mut page = [0; PAGE_SIZE];
        storage.read_page(page_id, &mut page)?;
        Ok(Some(page))
    }

    /// The content of a page held in RAM, `None` if it is not there. Reading
    /// it does not disturb the buffer pool.
    ///
    /// Page 0 is never cached: its RAM image is the header and catalog in
    /// memory over the stored page.
    pub(crate) fn ram_page(&mut self, page_id: PageId) -> Result<Option<PageData>> {
        if self.crashed {
            return Ok(None);
        }
        if page_id == 0 {
            let Some(mut page) = self.disk_page(0)? else {
                return Ok(None);
            };
            self.current_header().encode_into(&mut page);
            if let Some(schema) = self.schema() {
                schema.encode_into(&mut page)?;
            }
            return Ok(Some(page));
        }
        let staged = self
            .transaction
            .as_ref()
            .and_then(|t| t.staged.get(&page_id));
        Ok(staged
            .map(|page| **page)
            .or_else(|| self.pool.peek(page_id).copied()))
    }

    /// Simulates a power failure in place: RAM and any open transaction are
    /// lost, while the database file and the log stay exactly as they are.
    ///
    /// Until [`Self::recover`], only inspection works.
    pub fn simulate_crash(&mut self) -> Result<Vec<TraceEvent>> {
        if self.crashed {
            return Err(GlassError::DatabaseCrashed);
        }
        let mut candidates: Vec<PageId> = self
            .pool
            .frames_lru_order()
            .iter()
            .filter(|f| f.dirty)
            .map(|f| f.page_id)
            .collect();
        candidates.push(0);
        candidates.sort_unstable();
        // Pages of the open transaction never belonged to the database.
        self.transaction = None;
        let mut lost = Vec::new();
        for page_id in candidates {
            let ram = self.ram_page(page_id)?;
            if ram.is_some() && ram != self.disk_page(page_id)? {
                lost.push(page_id);
            }
        }

        self.pool.pager_mut().reload_page_zero()?;
        self.pool.reset();
        self.poisoned = None;
        self.crashed = true;

        self.trace.start();
        let wal_last_synced_lsn = self.wal.last_synced_lsn();
        self.trace.record_with(|| TraceEvent::CrashSimulated {
            lost_dirty_pages: lost,
            wal_last_synced_lsn,
        });
        self.trace.stop();
        Ok(self.trace.events())
    }

    /// Recovers a crashed or poisoned database in place, from what is in the
    /// database file and the log.
    pub fn recover(&mut self) -> Result<(RecoveryReport, Vec<TraceEvent>)> {
        if !self.crashed && self.poisoned.is_none() {
            return Err(GlassError::NotCrashed);
        }
        self.trace.start();
        let result = self.try_recover();
        self.trace.stop();
        result.map(|report| (report, self.trace.events()))
    }

    fn try_recover(&mut self) -> Result<RecoveryReport> {
        // Stays crashed if anything below fails.
        self.crashed = true;
        self.transaction = None;
        self.pool.reset();
        self.wal.prepare_recovery();
        let report = recover(self.pool.pager_mut().storage_mut(), &mut self.wal)?;
        self.pool.pager_mut().reload()?;
        self.pool.set_synced_lsn(self.wal.last_synced_lsn());
        self.poisoned = None;
        self.crashed = false;
        self.recovery = Some(report.clone());
        Ok(report)
    }

    pub(crate) fn ensure_usable(&self) -> Result<()> {
        if self.crashed {
            return Err(GlassError::DatabaseCrashed);
        }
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
        self.trace.record_with(|| TraceEvent::TxBegin { tx_id: id });
        self.wal.append_frame(id, WalRecordType::Begin, 0, &[])?;
        self.transaction = Some(Transaction {
            id,
            wal_start,
            header: *self.pool.pager().header(),
            catalog: self.pool.pager().catalog().cloned(),
            staged: StagedPages::new(),
        });
        Ok(id)
    }

    /// Makes the open transaction durable and visible.
    ///
    /// If it returns an error and the database stays usable, the transaction
    /// was discarded. If the database is left poisoned, the outcome is decided
    /// by the log and known only after recovery (all of it or nothing).
    pub fn commit(&mut self) -> Result<()> {
        self.commit_then(Vec::new())
    }

    /// [`Self::commit`], appending the `deferred` events once the commit record
    /// is durable (see [`crate::trace`]).
    fn commit_then(&mut self, deferred: Vec<TraceEvent>) -> Result<()> {
        self.ensure_usable()?;
        let transaction = self
            .transaction
            .take()
            .ok_or(GlassError::NoActiveTransaction)?;

        let outcome = self.log_commit(&transaction);
        self.trace.extend(deferred);
        let logged = match outcome {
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
        self.trace.record_with(|| TraceEvent::TxCommit {
            tx_id: transaction.id,
            pages_written: logged.pages,
        });
        Ok(())
    }

    /// Writes the transaction to the log and syncs it.
    fn log_commit(&mut self, transaction: &Transaction) -> Result<Logged> {
        let pager = self.pool.pager();
        let unchanged = transaction.header == *pager.header()
            && transaction.catalog.as_ref() == pager.catalog();
        let header_page = if unchanged {
            None
        } else {
            let mut page = self.pool.pager_mut().read_page(0)?;
            transaction.header.encode_into(&mut page);
            // Always: the stored page 0 lags behind until a checkpoint.
            if let Some(catalog) = &transaction.catalog {
                catalog.encode_into(&mut page)?;
            }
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
        Ok(Logged {
            pages: pages.len(),
            page_lsns,
        })
    }

    /// Hands durably logged pages to the pager and the buffer pool.
    fn apply(&mut self, transaction: &Transaction, logged: &Logged) -> Result<()> {
        // The header first: evictions check page ids against it.
        self.pool
            .pager_mut()
            .adopt(transaction.header, transaction.catalog.clone());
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
        self.trace.record_with(|| TraceEvent::TxRollback {
            tx_id: transaction.id,
        });
        Ok(())
    }

    /// Stores the table definition, in the open transaction or in its own.
    pub(crate) fn define_table(&mut self, schema: TableSchema) -> Result<()> {
        self.ensure_usable()?;
        if let Some(existing) = self.schema() {
            return Err(GlassError::TableAlreadyExists(existing.name.clone()));
        }
        schema.validate()?;
        let autocommit = self.transaction.is_none();
        if autocommit {
            self.begin()?;
        }
        let transaction = self
            .transaction
            .as_mut()
            .ok_or(GlassError::NoActiveTransaction)?;
        transaction.catalog = Some(schema);
        if autocommit {
            self.commit()?;
        }
        Ok(())
    }

    /// Runs `operation` in the open transaction, or in one of its own.
    pub(crate) fn write<T>(
        &mut self,
        operation: impl FnOnce(&mut BufferPool<Overlay<'_, S>>) -> Result<T>,
    ) -> Result<T> {
        self.ensure_usable()?;
        let autocommit = self.transaction.is_none();
        if autocommit {
            self.begin()?;
        }
        let mark = self.trace.mark();
        let result = self.in_overlay(operation);
        if !autocommit {
            return result;
        }
        match result {
            Ok(output) => {
                let deferred = self.trace.split_off(mark);
                self.commit_then(deferred)?;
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
        let last_checkpoint_lsn = self.pool.pager().header().last_checkpoint_lsn;
        self.trace.record_with(|| TraceEvent::CheckpointStart {
            last_checkpoint_lsn,
        });
        let frames = self.pool.frames_lru_order();
        // Page 0 is always rewritten.
        let pages_flushed = frames.iter().filter(|f| f.dirty).count() + 1;
        // Pages first: page 0 must not claim a checkpoint before they are
        // durable, or recovery would skip their log records.
        self.pool.sync()?;
        let lsn = self.wal.next_lsn();
        self.pool.pager_mut().set_last_checkpoint_lsn(lsn)?;
        self.pool.pager_mut().sync()?;
        self.trace.record_with(|| TraceEvent::PageWrite {
            page_id: 0,
            target: "disk".to_owned(),
        });
        self.wal
            .append_frame(0, WalRecordType::Checkpoint, 0, &[])?;
        self.wal.sync()?;
        self.pool.set_synced_lsn(self.wal.last_synced_lsn());
        self.wal.truncate_after_checkpoint()?;
        self.trace.record_with(|| TraceEvent::CheckpointFlush {
            pages_flushed,
            new_checkpoint_lsn: lsn,
        });
        Ok(())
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
