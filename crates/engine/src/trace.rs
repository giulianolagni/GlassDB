//! Telemetry: the events the engine emits and the collector that gathers them.
//!
//! Events are recorded only during [`Database::execute`](crate::Database::execute),
//! [`simulate_crash`](crate::Database::simulate_crash) and
//! [`recover`](crate::Database::recover); each call starts an empty list.
//!
//! # Order
//! Events appear in the order things happen, with **one deliberate exception**:
//! an autocommit `INSERT` or `DELETE`.
//!
//! The engine is NO-STEAL: it first runs the B+Tree operation on a private copy
//! in memory and only then logs the changed pages. The telemetry presents the
//! write-ahead order instead, holding back what the operation emitted until the
//! commit record is durable:
//!
//! ```text
//! QueryParsed
//! TxBegin, WalAppend(BEGIN), WalAppend(PAGE_WRITE)*, WalAppend(COMMIT), WalSync
//! BufferHit | BufferMiss | PageRead | NodeVisit | NodeSplit | NodeMerge   (held back)
//! PageWrite(ram) | BufferEvict, TxCommit
//! ```
//!
//! So `WalAppend` < `WalSync` < `NodeVisit` < `NodeSplit`/`NodeMerge`: what is
//! shown is when the change becomes real, not when it was computed.
//!
//! Inside an explicit transaction nothing is held back: `NodeVisit` and
//! `NodeSplit` come with the statement, and the pages are logged by `COMMIT`.
//! A failed statement keeps the physical order too.
//!
//! # Scope
//! `Buffer*` events describe the shared buffer pool only, not the private pool
//! a transaction uses for its copy. `PageRead.source` is `"disk"` or `"tx"`
//! (the transaction's staged copy); `PageWrite.target` is `"ram"` (installed in
//! the pool by a commit) or `"disk"`.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

/// Something the engine did.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type")]
pub enum TraceEvent {
    /// A statement was parsed.
    QueryParsed { sql: String, command: String },
    /// A record was appended to the log.
    WalAppend {
        lsn: u64,
        tx_id: u64,
        record_type: String,
        page_id: u32,
        payload_len: usize,
    },
    /// The log became durable up to this LSN.
    WalSync { up_to_lsn: u64 },
    /// The page was already in the buffer pool.
    BufferHit { page_id: u32 },
    /// The page had to be loaded.
    BufferMiss { page_id: u32 },
    /// A frame was removed to make room.
    BufferEvict { page_id: u32, dirty: bool },
    /// A page was read.
    PageRead { page_id: u32, source: String },
    /// A page was written.
    PageWrite { page_id: u32, target: String },
    /// A B+Tree node was traversed; `depth` is `0` at the root.
    NodeVisit {
        page_id: u32,
        node_type: String,
        keys: Vec<i64>,
        depth: usize,
    },
    /// A node was split, moving entries to `new_page_id`.
    NodeSplit {
        page_id: u32,
        new_page_id: u32,
        promoted_key: i64,
        node_type: String,
    },
    /// `right_page_id` was merged into `left_page_id` and freed.
    NodeMerge {
        left_page_id: u32,
        right_page_id: u32,
        node_type: String,
    },
    /// A transaction started.
    TxBegin { tx_id: u64 },
    /// A transaction committed, logging `pages_written` page images.
    TxCommit { tx_id: u64, pages_written: usize },
    /// A transaction was abandoned.
    TxRollback { tx_id: u64 },
    /// A checkpoint started.
    CheckpointStart { last_checkpoint_lsn: u64 },
    /// A checkpoint wrote the dirty pages and emptied the log.
    CheckpointFlush {
        pages_flushed: usize,
        new_checkpoint_lsn: u64,
    },
    /// Power was lost: `lost_dirty_pages` were only in RAM.
    CrashSimulated {
        lost_dirty_pages: Vec<u32>,
        wal_last_synced_lsn: u64,
    },
    /// Recovery read the log.
    RecoveryStart {
        wal_frames: usize,
        last_checkpoint_lsn: u64,
    },
    /// Recovery reapplied a logged page.
    RecoveryReplay { lsn: u64, tx_id: u64, page_id: u32 },
    /// Recovery ignored a transaction.
    RecoveryDiscard { tx_id: u64, reason: String },
}

#[derive(Debug, Default)]
struct State {
    recording: bool,
    events: Vec<TraceEvent>,
}

/// Accumulates events. Clones share the same list, so that every layer of one
/// database appends to it in order. A new collector is not recording.
#[derive(Debug, Clone, Default)]
pub struct TraceCollector {
    state: Arc<Mutex<State>>,
}

impl TraceCollector {
    /// Creates an idle collector.
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // The list stays meaningful even if a holder of the lock panicked.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Empties the list and starts recording.
    pub fn start(&self) {
        let mut state = self.state();
        state.events.clear();
        state.recording = true;
    }

    /// Stops recording, keeping what was gathered.
    pub fn stop(&self) {
        self.state().recording = false;
    }

    /// Appends the event built by `make`, which runs only while recording.
    pub fn record_with(&self, make: impl FnOnce() -> TraceEvent) {
        let mut state = self.state();
        if state.recording {
            state.events.push(make());
        }
    }

    /// The events gathered since the last [`Self::start`].
    pub fn events(&self) -> Vec<TraceEvent> {
        self.state().events.clone()
    }

    /// Position to later [`Self::split_off`] from.
    pub(crate) fn mark(&self) -> usize {
        self.state().events.len()
    }

    /// Removes and returns the events recorded from `mark` on.
    pub(crate) fn split_off(&self, mark: usize) -> Vec<TraceEvent> {
        let mut state = self.state();
        let at = mark.min(state.events.len());
        state.events.split_off(at)
    }

    /// Puts back events taken by [`Self::split_off`].
    pub(crate) fn extend(&self, events: Vec<TraceEvent>) {
        self.state().events.extend(events);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DbConfig;
    use crate::db::Database;
    use crate::storage::MemoryBackend;
    use crate::wal::MemoryWalBackend;

    type Db = Database<MemoryBackend, MemoryWalBackend>;

    fn table() -> Db {
        let mut db = Database::open(
            MemoryBackend::new(),
            MemoryWalBackend::new(),
            DbConfig::didactic(),
        )
        .unwrap();
        db.execute("CREATE TABLE t (id INT PRIMARY KEY, v TEXT)")
            .unwrap();
        db
    }

    fn insert(db: &mut Db, id: i64) -> Vec<TraceEvent> {
        db.execute(&format!("INSERT INTO t VALUES ({id}, 'x')"))
            .unwrap()
            .events
    }

    fn first(events: &[TraceEvent], wanted: impl Fn(&TraceEvent) -> bool) -> usize {
        events
            .iter()
            .position(wanted)
            .unwrap_or_else(|| panic!("event missing in {events:#?}"))
    }

    fn has(events: &[TraceEvent], wanted: impl Fn(&TraceEvent) -> bool) -> bool {
        events.iter().any(wanted)
    }

    #[test]
    fn insert_with_split_is_logged_and_synced_before_the_tree_events() {
        use TraceEvent as E;
        let mut db = table();
        for id in 1..=3 {
            insert(&mut db, id);
        }
        let events = insert(&mut db, 4);
        let append = first(&events, |e| matches!(e, E::WalAppend { .. }));
        let sync = first(&events, |e| matches!(e, E::WalSync { .. }));
        let visit = first(&events, |e| matches!(e, E::NodeVisit { .. }));
        let split = first(&events, |e| matches!(e, E::NodeSplit { .. }));
        assert!(
            append < sync && sync < visit && visit < split,
            "{events:#?}"
        );

        assert!(matches!(&events[0], E::QueryParsed { command, .. } if command == "INSERT"));
        assert!(matches!(events[1], E::TxBegin { .. }));
        assert!(
            matches!(events.last(), Some(E::TxCommit { pages_written, .. }) if *pages_written >= 4)
        );
        // Every page image is appended before the single sync.
        assert!(events[sync..]
            .iter()
            .all(|e| !matches!(e, E::WalAppend { .. })));
        assert_eq!(
            events[split],
            E::NodeSplit {
                page_id: 1,
                new_page_id: 2,
                promoted_key: 3,
                node_type: "LEAF".to_owned()
            }
        );
        assert_eq!(
            events[visit],
            E::NodeVisit {
                page_id: 1,
                node_type: "LEAF".to_owned(),
                keys: vec![1, 2, 3],
                depth: 0
            }
        );
    }

    #[test]
    fn deletes_report_merges_after_the_log_is_synced() {
        use TraceEvent as E;
        let mut db = table();
        for id in 1..=30 {
            insert(&mut db, id);
        }
        let mut internal_split = false;
        let mut merges = Vec::new();
        for id in 1..=30 {
            let events = db
                .execute(&format!("DELETE FROM t WHERE id = {id}"))
                .unwrap()
                .events;
            if has(&events, |e| matches!(e, E::NodeMerge { .. })) {
                let sync = first(&events, |e| matches!(e, E::WalSync { .. }));
                assert!(sync < first(&events, |e| matches!(e, E::NodeMerge { .. })));
                merges.extend(events.iter().filter_map(|e| match e {
                    E::NodeMerge { node_type, .. } => Some(node_type.clone()),
                    _ => None,
                }));
            }
        }
        for id in 100..130 {
            internal_split |= has(
                &insert(&mut db, id),
                |e| matches!(e, E::NodeSplit { node_type, .. } if node_type == "INTERNAL"),
            );
        }
        assert!(internal_split);
        assert!(merges.iter().any(|t| t == "LEAF"));
        assert!(merges.iter().any(|t| t == "INTERNAL"));
    }

    #[test]
    fn explicit_transactions_log_pages_at_commit() {
        use TraceEvent as E;
        let mut db = table();
        let begin = db.execute("BEGIN").unwrap().events;
        assert!(has(&begin, |e| matches!(e, E::TxBegin { .. })));
        let inside = insert(&mut db, 1);
        assert!(!has(&inside, |e| matches!(e, E::WalAppend { .. })));
        insert(&mut db, 2);
        let read = db.execute("SELECT * FROM t").unwrap().events;
        assert!(has(&read, |e| matches!(e, E::NodeVisit { .. })));
        assert!(has(
            &read,
            |e| matches!(e, E::PageRead { source, .. } if source == "tx")
        ));
        let commit = db.execute("COMMIT").unwrap().events;
        assert!(has(
            &commit,
            |e| matches!(e, E::WalAppend { record_type, payload_len: 4096, .. } if record_type == "PAGE_WRITE")
        ));
        assert!(has(
            &commit,
            |e| matches!(e, E::PageWrite { target, .. } if target == "ram")
        ));
        assert!(has(&commit, |e| matches!(e, E::TxCommit { .. })));

        db.execute("BEGIN").unwrap();
        insert(&mut db, 3);
        let rollback = db.execute("ROLLBACK").unwrap().events;
        assert!(has(&rollback, |e| matches!(e, E::TxRollback { .. })));
        assert!(has(
            &rollback,
            |e| matches!(e, E::WalAppend { record_type, .. } if record_type == "ROLLBACK")
        ));
    }

    #[test]
    fn buffer_pool_hits_misses_and_evictions_are_reported() {
        use TraceEvent as E;
        let mut db = table();
        for id in 1..=30 {
            insert(&mut db, id);
        }
        db.execute("CHECKPOINT").unwrap();
        let scan = db.execute("SELECT * FROM t").unwrap().events;
        assert!(has(&scan, |e| matches!(e, E::BufferMiss { .. })));
        assert!(has(
            &scan,
            |e| matches!(e, E::PageRead { source, .. } if source == "disk")
        ));
        assert!(has(&scan, |e| matches!(
            e,
            E::BufferEvict { dirty: false, .. }
        )));
        let sql = "SELECT * FROM t WHERE id = 30";
        db.execute(sql).unwrap();
        let again = db.execute(sql).unwrap().events;
        assert!(has(&again, |e| matches!(e, E::BufferHit { .. })));
        assert!(!has(&again, |e| matches!(e, E::BufferMiss { .. })));

        // Enough commits to push dirty pages out of a four frame pool.
        let mut dirty_eviction = false;
        for id in 31..=60 {
            dirty_eviction |= has(&insert(&mut db, id), |e| {
                matches!(e, E::BufferEvict { dirty: true, .. })
            });
        }
        assert!(dirty_eviction);
    }

    #[test]
    fn checkpoint_crash_and_recovery_are_reported() {
        use TraceEvent as E;
        let mut db = table();
        insert(&mut db, 1);
        let checkpoint = db.execute("CHECKPOINT").unwrap().events;
        let start = first(&checkpoint, |e| matches!(e, E::CheckpointStart { .. }));
        let flush = first(&checkpoint, |e| {
            matches!(
                e,
                E::CheckpointFlush {
                    pages_flushed: 2..,
                    ..
                }
            )
        });
        let disk = first(
            &checkpoint,
            |e| matches!(e, E::PageWrite { target, .. } if target == "disk"),
        );
        assert!(start < disk && disk < flush);

        insert(&mut db, 2);
        db.execute("BEGIN").unwrap();
        db.execute("ROLLBACK").unwrap();
        db.execute("BEGIN").unwrap();
        insert(&mut db, 3);

        let crash = db.simulate_crash().unwrap();
        assert!(matches!(
            crash.as_slice(),
            [E::CrashSimulated { lost_dirty_pages, wal_last_synced_lsn }]
                if !lost_dirty_pages.is_empty() && *wal_last_synced_lsn > 0
        ));
        assert_eq!(crash, db.last_events());

        let (report, events) = db.recover().unwrap();
        assert!(matches!(events[0], E::RecoveryStart { wal_frames, .. } if wal_frames > 0));
        let replayed = events
            .iter()
            .filter(|e| matches!(e, E::RecoveryReplay { .. }))
            .count();
        assert_eq!(replayed, report.replayed_pages);
        assert!(replayed > 0);
        let reasons: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                E::RecoveryDiscard { reason, .. } => Some(reason.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(reasons, ["rolled back", "no COMMIT record in the log"]);
    }

    #[test]
    fn a_failed_statement_keeps_its_events() {
        use TraceEvent as E;
        let mut db = table();
        insert(&mut db, 1);
        assert!(db.execute("INSERT INTO t VALUES (1, 'y')").is_err());
        let events = db.last_events();
        assert!(has(&events, |e| matches!(e, E::NodeVisit { .. })));
        assert!(has(&events, |e| matches!(e, E::TxRollback { .. })));
    }

    #[test]
    fn the_low_level_api_records_nothing() {
        let mut db = table();
        db.execute("CHECKPOINT").unwrap();
        let before = db.last_events();
        db.insert(5, b"raw".to_vec()).unwrap();
        assert_eq!(db.last_events(), before);
    }

    #[test]
    fn events_are_tagged_json() {
        let event = TraceEvent::BufferEvict {
            page_id: 3,
            dirty: true,
        };
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(json, r#"{"type":"BufferEvict","page_id":3,"dirty":true}"#);
        assert_eq!(serde_json::from_str::<TraceEvent>(&json).unwrap(), event);
    }
}
