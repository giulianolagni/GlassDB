//! Crash scenarios. Every one of them reopens the database from what was on
//! "disk", checks the tree invariants and page accounting, and compares the
//! content with a `BTreeMap` oracle.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::rc::Rc;

use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};

use super::*;
use crate::btree::{tree_stats, TreeStats};
use crate::config::DbConfig;
use crate::db::Database;
use crate::error::{GlassError, Result};
use crate::storage::{MemoryBackend, PageData, PageId, StorageBackend, PAGE_SIZE};

type Db = Database<MemoryBackend, MemoryWalBackend>;
type Oracle = BTreeMap<i64, Vec<u8>>;

/// Size of a frame without payload (`BEGIN`, `COMMIT`, ...).
const BARE_FRAME: usize = FRAME_HEADER_SIZE + FRAME_CRC_SIZE;
const PAGE_FRAME: usize = BARE_FRAME + PAGE_SIZE;

fn config(max_keys: u32, capacity: usize) -> DbConfig {
    DbConfig {
        max_keys_per_node: max_keys,
        buffer_pool_capacity: capacity,
    }
}

fn open(storage: MemoryBackend, wal: MemoryWalBackend, config: DbConfig) -> Db {
    Database::open(storage, wal, config).unwrap()
}

fn new_db(config: DbConfig) -> Db {
    open(MemoryBackend::new(), MemoryWalBackend::new(), config)
}

fn value(key: i64) -> Vec<u8> {
    format!("v{key}").into_bytes()
}

fn put_value<S: StorageBackend, W: WalBackend>(
    db: &mut Database<S, W>,
    oracle: &mut Oracle,
    key: i64,
    value: Vec<u8>,
) {
    db.insert(key, value.clone()).unwrap();
    oracle.insert(key, value);
}

fn put<S: StorageBackend, W: WalBackend>(db: &mut Database<S, W>, oracle: &mut Oracle, key: i64) {
    put_value(db, oracle, key, value(key));
}

fn remove<S: StorageBackend, W: WalBackend>(
    db: &mut Database<S, W>,
    oracle: &mut Oracle,
    key: i64,
) {
    assert_eq!(db.delete(key).unwrap(), oracle.remove(&key), "key {key}");
}

/// A database holding `keys`, one committed transaction each.
fn seeded(config: DbConfig, keys: impl IntoIterator<Item = i64>) -> (Db, Oracle) {
    let mut db = new_db(config);
    let mut oracle = Oracle::new();
    for key in keys {
        put(&mut db, &mut oracle, key);
    }
    (db, oracle)
}

fn stats<S: StorageBackend, W: WalBackend>(db: &mut Database<S, W>) -> TreeStats {
    tree_stats(db.pool_mut()).unwrap()
}

fn page_count<S: StorageBackend, W: WalBackend>(db: &Database<S, W>) -> u32 {
    db.pool().pager().header().page_count
}

/// Invariants hold, content matches and no page leaked.
fn verify<S: StorageBackend, W: WalBackend>(db: &mut Database<S, W>, oracle: &Oracle) {
    db.assert_tree_invariants().unwrap();
    let expected: Vec<(i64, Vec<u8>)> = oracle.iter().map(|(&k, v)| (k, v.clone())).collect();
    assert_eq!(db.scan_all().unwrap(), expected);

    let stats = stats(db);
    let header = *db.pool().pager().header();
    let mut next = header.freelist_head;
    let mut free = 0;
    while next != 0 {
        let page = db.pool_mut().fetch_page(next).unwrap();
        assert_eq!(page[0], crate::pager::PAGE_TYPE_FREE);
        let following = u32::from_le_bytes([page[8], page[9], page[10], page[11]]);
        db.pool_mut().unpin_page(next, false).unwrap();
        next = following;
        free += 1;
        assert!(free < header.page_count, "freelist cycle");
    }
    assert_eq!(
        stats.internal_nodes + stats.leaf_nodes + free + 1,
        header.page_count,
        "leaked page"
    );
}

/// Power failure, then reopen.
fn reboot(db: Db, config: DbConfig) -> Db {
    let (storage, wal) = db.simulate_crash();
    open(storage, wal, config)
}

fn recovered(db: Db, config: DbConfig, oracle: &Oracle) -> Db {
    let mut db = reboot(db, config);
    verify(&mut db, oracle);
    db
}

/// The recovered database accepts writes that survive another crash.
fn still_works(mut db: Db, config: DbConfig, mut oracle: Oracle) {
    for key in 10_000..10_008 {
        put(&mut db, &mut oracle, key);
    }
    recovered(db, config, &oracle);
}

fn crashed<T: Debug>(result: Result<T>) {
    assert!(
        matches!(result, Err(GlassError::SimulatedCrash(_))),
        "expected a simulated crash, got {result:?}"
    );
}

fn report(db: &Db) -> &RecoveryReport {
    db.last_recovery_report().unwrap()
}

fn pages_of(storage: &mut MemoryBackend) -> Vec<PageData> {
    (0..storage.page_count())
        .map(|id| {
            let mut page = [0; PAGE_SIZE];
            storage.read_page(id, &mut page).unwrap();
            page
        })
        .collect()
}

/// Arms `point`, runs the auto-commit `operation`, which must crash, and
/// recovers. `oracle` must already describe the expected outcome.
fn crash_on<T: Debug>(
    mut db: Db,
    config: DbConfig,
    point: FaultPoint,
    oracle: &Oracle,
    operation: impl FnOnce(&mut Db) -> Result<T>,
) -> Db {
    db.fault_injector_mut().arm(point);
    crashed(operation(&mut db));
    recovered(db, config, oracle)
}

// ---------------------------------------------------------------------------
// 1. Crash before the COMMIT record: nothing of the transaction survives.
// ---------------------------------------------------------------------------

const BEFORE: FaultPoint = FaultPoint::BeforeCommitSync;

#[test]
fn before_commit_first_insert_into_empty_database() {
    let config = config(3, 4);
    let db = new_db(config);
    let mut db = crash_on(db, config, BEFORE, &Oracle::new(), |db| {
        db.insert(1, value(1))
    });
    assert_eq!(report(&db).discarded_txs, [1]);
    assert!(report(&db).replayed_txs.is_empty());
    assert_eq!(page_count(&db), 1);
    assert_eq!(db.insert(1, value(1)).unwrap(), None);
}

#[test]
fn before_commit_single_insert() {
    let config = config(4, 4);
    let (db, oracle) = seeded(config, [1, 2]);
    let db = crash_on(db, config, BEFORE, &oracle, |db| db.insert(3, value(3)));
    still_works(db, config, oracle);
}

#[test]
fn before_commit_overwrite_keeps_old_value() {
    let config = config(3, 4);
    let (db, oracle) = seeded(config, 1..=12);
    let mut db = crash_on(db, config, BEFORE, &oracle, |db| {
        db.insert(5, vec![0xEE; 40])
    });
    assert_eq!(db.get(5).unwrap(), Some(value(5)));
}

#[test]
fn before_commit_delete_keeps_the_key() {
    let config = config(3, 4);
    let (db, oracle) = seeded(config, 1..=12);
    let mut db = crash_on(db, config, BEFORE, &oracle, |db| db.delete(7));
    assert_eq!(db.get(7).unwrap(), Some(value(7)));
}

#[test]
fn before_commit_multi_operation_transaction() {
    let config = config(3, 4);
    let (mut db, oracle) = seeded(config, 1..=10);
    db.begin().unwrap();
    for key in 11..=40 {
        db.insert(key, value(key)).unwrap();
    }
    for key in 1..=5 {
        db.delete(key).unwrap();
    }
    db.insert(8, b"changed".to_vec()).unwrap();
    // Read-your-writes, before the crash throws them away.
    assert_eq!(db.get(40).unwrap(), Some(value(40)));
    assert_eq!(db.get(1).unwrap(), None);
    assert_eq!(db.range_scan(4, 8).unwrap().len(), 3);
    db.assert_tree_invariants().unwrap();
    db.fault_injector_mut().arm(BEFORE);
    crashed(db.commit());
    let db = recovered(db, config, &oracle);
    still_works(db, config, oracle);
}

#[test]
fn before_commit_leaf_split() {
    let config = config(3, 4);
    let (db, oracle) = seeded(config, 1..=5);
    let mut db = crash_on(db, config, BEFORE, &oracle, |db| db.insert(6, value(6)));
    let pages = page_count(&db);
    db.insert(6, value(6)).unwrap();
    assert!(page_count(&db) > pages, "the insert did not split");
}

#[test]
fn before_commit_root_split() {
    let config = config(4, 4);
    let (db, oracle) = seeded(config, 1..=4);
    let mut db = crash_on(db, config, BEFORE, &oracle, |db| db.insert(5, value(5)));
    assert_eq!(stats(&mut db).depth, 1);
    db.insert(5, value(5)).unwrap();
    assert_eq!(stats(&mut db).depth, 2);
}

#[test]
fn before_commit_deletes_with_merges() {
    let config = config(3, 4);
    let (mut db, oracle) = seeded(config, 1..=30);
    let nodes = stats(&mut db).leaf_nodes;
    db.begin().unwrap();
    for key in 5..=25 {
        db.delete(key).unwrap();
    }
    db.fault_injector_mut().arm(BEFORE);
    crashed(db.commit());
    let mut db = recovered(db, config, &oracle);
    assert_eq!(stats(&mut db).leaf_nodes, nodes);
}

#[test]
fn before_commit_delete_then_reinsert() {
    let config = config(3, 4);
    let (mut db, oracle) = seeded(config, 1..=20);
    db.begin().unwrap();
    for key in 1..=20 {
        db.delete(key).unwrap();
        db.insert(key, b"again".to_vec()).unwrap();
    }
    db.fault_injector_mut().arm(BEFORE);
    crashed(db.commit());
    recovered(db, config, &oracle);
}

#[test]
fn before_commit_emptying_the_tree() {
    let config = config(3, 4);
    let (mut db, oracle) = seeded(config, 1..=15);
    db.begin().unwrap();
    for key in 1..=15 {
        db.delete(key).unwrap();
    }
    assert!(db.scan_all().unwrap().is_empty());
    db.fault_injector_mut().arm(BEFORE);
    crashed(db.commit());
    recovered(db, config, &oracle);
}

#[test]
fn before_commit_with_large_values() {
    let config = config(16, 4);
    let mut db = new_db(config);
    let mut oracle = Oracle::new();
    for key in [1, 3] {
        put_value(&mut db, &mut oracle, key, vec![key as u8; 2000]);
    }
    let db = crash_on(db, config, BEFORE, &oracle, |db| {
        db.insert(2, vec![2; 3900])
    });
    still_works(db, config, oracle);
}

#[test]
fn before_commit_power_loss_drops_the_unsynced_log() {
    let config = config(3, 4);
    let (mut db, oracle) = seeded(config, 1..=8);
    db.fault_injector_mut().arm(BEFORE);
    crashed(db.insert(9, value(9)));
    let (storage, mut wal) = db.into_backends();
    wal.discard_unsynced();
    let mut db = open(storage, wal, config);
    verify(&mut db, &oracle);
    assert!(report(&db).discarded_txs.is_empty());
    assert!(!report(&db).corrupt_tail_detected);
}

#[test]
fn crash_with_a_transaction_never_committed() {
    let config = config(3, 1);
    let (mut db, oracle) = seeded(config, 1..=10);
    let tx = db.begin().unwrap();
    for key in 11..=30 {
        db.insert(key, value(key)).unwrap();
    }
    let db = recovered(db, config, &oracle);
    assert_eq!(report(&db).discarded_txs, [tx]);
}

// ---------------------------------------------------------------------------
// 2. Crash after COMMIT is durable, before the database file is touched.
// ---------------------------------------------------------------------------

const AFTER: FaultPoint = FaultPoint::AfterCommitSyncBeforeDbFlush;

#[test]
fn after_commit_first_insert_into_empty_database() {
    let config = config(3, 4);
    let oracle = Oracle::from([(1, value(1))]);
    let db = crash_on(new_db(config), config, AFTER, &oracle, |db| {
        db.insert(1, value(1))
    });
    assert_eq!(report(&db).replayed_txs, [1]);
    assert_eq!(report(&db).replayed_pages, 2);
    assert!(report(&db).discarded_txs.is_empty());
    still_works(db, config, oracle);
}

#[test]
fn after_commit_leaf_split() {
    let config = config(3, 4);
    let (db, mut oracle) = seeded(config, 1..=5);
    let pages = page_count(&db);
    oracle.insert(6, value(6));
    let db = crash_on(db, config, AFTER, &oracle, |db| db.insert(6, value(6)));
    assert!(page_count(&db) > pages, "the insert did not split");
    still_works(db, config, oracle);
}

/// First key of the sequence `1, 2, ...` whose insert makes the tree `depth`
/// levels deep.
fn key_reaching_depth(max_keys: u32, depth: u32) -> i64 {
    let mut db = new_db(config(max_keys, 8));
    (1..)
        .find(|&key| {
            db.insert(key, value(key)).unwrap();
            stats(&mut db).depth == depth
        })
        .unwrap()
}

/// Crashes on the insert that cascades splits up to a new third level.
fn cascading_split(max_keys: u32, point: FaultPoint) {
    let config = config(max_keys, 4);
    let key = key_reaching_depth(max_keys, 3);
    let (db, mut oracle) = seeded(config, 1..key);
    let pages = page_count(&db);
    if point == AFTER {
        oracle.insert(key, value(key));
    }
    let mut db = crash_on(db, config, point, &oracle, |db| db.insert(key, value(key)));
    if point != AFTER {
        assert_eq!((stats(&mut db).depth, page_count(&db)), (2, pages));
        put(&mut db, &mut oracle, key);
    }
    // A leaf, an internal node and a root were created.
    assert_eq!((stats(&mut db).depth, page_count(&db)), (3, pages + 3));
    still_works(db, config, oracle);
}

#[test]
fn after_commit_cascading_split_max_keys_3() {
    cascading_split(3, AFTER);
}

#[test]
fn after_commit_cascading_split_max_keys_4() {
    cascading_split(4, AFTER);
}

#[test]
fn before_commit_cascading_split_max_keys_3() {
    cascading_split(3, BEFORE);
}

#[test]
fn before_commit_cascading_split_max_keys_4() {
    cascading_split(4, BEFORE);
}

#[test]
fn after_commit_overwrite() {
    let config = config(3, 4);
    let (db, mut oracle) = seeded(config, 1..=12);
    oracle.insert(5, b"new".to_vec());
    crash_on(db, config, AFTER, &oracle, |db| {
        db.insert(5, b"new".to_vec())
    });
}

#[test]
fn after_commit_delete_with_merge() {
    let config = config(3, 4);
    let (mut db, mut oracle) = seeded(config, 1..=12);
    for key in 1..=5 {
        remove(&mut db, &mut oracle, key);
    }
    oracle.remove(&6);
    let db = crash_on(db, config, AFTER, &oracle, |db| db.delete(6));
    still_works(db, config, oracle);
}

#[test]
fn after_commit_deleting_the_last_key() {
    let config = config(3, 4);
    let (db, _) = seeded(config, [1]);
    let db = crash_on(db, config, AFTER, &Oracle::new(), |db| db.delete(1));
    assert_eq!(db.pool().pager().header().root_page_id, 0);
    assert_eq!(db.pool().pager().header().freelist_head, 1);
}

#[test]
fn after_commit_multi_operation_transaction() {
    let config = config(3, 4);
    let (mut db, mut oracle) = seeded(config, 1..=10);
    db.begin().unwrap();
    for key in 11..=40 {
        put(&mut db, &mut oracle, key);
    }
    for key in 1..=20 {
        remove(&mut db, &mut oracle, key);
    }
    db.fault_injector_mut().arm(AFTER);
    crashed(db.commit());
    let db = recovered(db, config, &oracle);
    still_works(db, config, oracle);
}

#[test]
fn after_commit_many_transactions_living_only_in_ram_and_log() {
    // The pool never evicts: the file holds only the initial page 0.
    let config = config(4, 512);
    let (db, mut oracle) = seeded(config, 1..=60);
    assert_eq!(db.pool().metrics().evictions, 0);
    oracle.insert(61, value(61));
    let db = crash_on(db, config, AFTER, &oracle, |db| db.insert(61, value(61)));
    assert_eq!(report(&db).replayed_txs.len(), 61);
}

#[test]
fn after_commit_split_reusing_freed_pages() {
    let config = config(3, 4);
    let (mut db, mut oracle) = seeded(config, 1..=20);
    for key in 1..=14 {
        remove(&mut db, &mut oracle, key);
    }
    assert_ne!(db.pool().pager().header().freelist_head, 0);
    let pages = page_count(&db);
    db.begin().unwrap();
    for key in 100..106 {
        put(&mut db, &mut oracle, key);
    }
    db.fault_injector_mut().arm(AFTER);
    crashed(db.commit());
    let db = recovered(db, config, &oracle);
    assert_eq!(page_count(&db), pages, "freed pages were not reused");
}

#[test]
fn after_commit_three_way_split_of_large_values() {
    let config = config(16, 4);
    let mut db = new_db(config);
    let mut oracle = Oracle::new();
    for key in [1, 3] {
        put_value(&mut db, &mut oracle, key, vec![key as u8; 2000]);
    }
    oracle.insert(2, vec![2; 3900]);
    let mut db = crash_on(db, config, AFTER, &oracle, |db| db.insert(2, vec![2; 3900]));
    assert_eq!(stats(&mut db).leaf_nodes, 3);
}

#[test]
fn after_commit_power_loss_keeps_the_synced_log() {
    let config = config(3, 4);
    let (mut db, mut oracle) = seeded(config, 1..=9);
    db.fault_injector_mut().arm(AFTER);
    crashed(db.insert(10, value(10)));
    oracle.insert(10, value(10));
    let (storage, mut wal) = db.into_backends();
    wal.discard_unsynced();
    verify(&mut open(storage, wal, config), &oracle);
}

#[test]
fn after_commit_with_a_single_frame_pool() {
    let config = config(3, 1);
    let (db, mut oracle) = seeded(config, 1..=40);
    oracle.insert(41, value(41));
    let db = crash_on(db, config, AFTER, &oracle, |db| db.insert(41, value(41)));
    still_works(db, config, oracle);
}

#[test]
fn after_commit_database_file_is_still_old() {
    let config = config(3, 64);
    let (mut db, oracle) = seeded(config, 1..=5);
    db.checkpoint().unwrap();
    let (mut storage, wal) = db.into_backends();
    let before = pages_of(&mut storage);

    let mut db = open(storage, wal, config);
    db.fault_injector_mut().arm(AFTER);
    crashed(db.insert(6, value(6)));
    let (mut storage, wal) = db.into_backends();
    assert!(pages_of(&mut storage) == before, "database file changed");

    let mut expected = oracle;
    expected.insert(6, value(6));
    verify(&mut open(storage, wal, config), &expected);
}

// ---------------------------------------------------------------------------
// 3. Damaged log tail: recovery truncates it and keeps every earlier commit.
// ---------------------------------------------------------------------------

/// A database with the last transaction (an insert that splits a leaf) logged
/// but not applied, so that any damage to the log tail is a legitimate torn
/// write. Returns the backends, the log length before that transaction and the
/// state without it.
fn torn_setup() -> (MemoryBackend, MemoryWalBackend, usize, Oracle) {
    let (mut db, oracle) = seeded(config(3, 4), 1..=5);
    let before = db.wal().len() as usize;
    db.fault_injector_mut().arm(AFTER);
    crashed(db.insert(6, value(6)));
    let (storage, wal) = db.into_backends();
    (storage, wal, before, oracle)
}

/// Damages the tail, recovers and checks that exactly the last transaction was
/// lost.
fn damaged_tail(damage: impl FnOnce(&mut MemoryWalBackend)) -> RecoveryReport {
    let (storage, mut wal, _, oracle) = torn_setup();
    damage(&mut wal);
    let damaged_len = wal.bytes().len();
    let mut db = open(storage, wal, config(3, 4));
    verify(&mut db, &oracle);
    let report = report(&db).clone();
    assert!(report.corrupt_tail_detected);
    assert!(report.truncated_bytes > 0);
    assert_eq!(
        db.wal().len() as usize,
        damaged_len - report.truncated_bytes
    );
    still_works(db, config(3, 4), oracle);
    report
}

#[test]
fn torn_tail_of_one_byte() {
    let report = damaged_tail(|wal| wal.chop_tail(1));
    assert_eq!(report.truncated_bytes, BARE_FRAME - 1);
    assert_eq!(report.discarded_txs.len(), 1);
}

#[test]
fn torn_tail_in_the_middle_of_a_header() {
    let report = damaged_tail(|wal| wal.chop_tail(BARE_FRAME - 10));
    assert_eq!(report.truncated_bytes, 10);
}

#[test]
fn torn_tail_in_the_middle_of_a_payload() {
    let report = damaged_tail(|wal| wal.chop_tail(BARE_FRAME + 2000));
    assert_eq!(report.truncated_bytes, PAGE_FRAME - 2000);
}

#[test]
fn torn_tail_in_the_middle_of_a_checksum() {
    let report = damaged_tail(|wal| wal.chop_tail(2));
    assert_eq!(report.truncated_bytes, BARE_FRAME - 2);
}

#[test]
fn bit_flip_in_the_checksum() {
    let report = damaged_tail(|wal| assert!(wal.flip_bit(1, 7)));
    assert_eq!(report.truncated_bytes, BARE_FRAME);
}

#[test]
fn bit_flip_in_a_payload() {
    let report = damaged_tail(|wal| assert!(wal.flip_bit(BARE_FRAME + 100, 2)));
    // The damaged page image and the commit after it.
    assert_eq!(report.truncated_bytes, PAGE_FRAME + BARE_FRAME);
}

#[test]
fn bit_flip_in_the_payload_length() {
    damaged_tail(|wal| assert!(wal.flip_bit(BARE_FRAME - 21, 6)));
}

/// Appends `garbage` after a fully committed log: nothing may be lost.
fn appended_garbage(garbage: &[u8]) {
    let (storage, mut wal, _, mut oracle) = torn_setup();
    oracle.insert(6, value(6));
    wal.append(garbage).unwrap();
    let mut db = open(storage, wal, config(3, 4));
    verify(&mut db, &oracle);
    assert!(report(&db).corrupt_tail_detected);
    assert_eq!(report(&db).truncated_bytes, garbage.len());
    assert!(report(&db).discarded_txs.is_empty());
    still_works(db, config(3, 4), oracle);
}

#[test]
fn random_garbage_after_valid_commits() {
    let mut rng = StdRng::seed_from_u64(7);
    let garbage: Vec<u8> = (0..9000).map(|_| rng.random()).collect();
    appended_garbage(&garbage);
}

#[test]
fn zeros_after_valid_commits() {
    appended_garbage(&[0; 512]);
}

#[test]
fn short_garbage_after_valid_commits() {
    appended_garbage(&[0xFF; 3]);
}

#[test]
fn invalid_record_type_with_a_valid_checksum() {
    let mut frame = Vec::new();
    frame.extend_from_slice(&1_000u64.to_le_bytes());
    frame.extend_from_slice(&1_000u64.to_le_bytes());
    frame.push(42);
    frame.extend_from_slice(&[0; 8]);
    let crc = crc32fast::hash(&frame);
    frame.extend_from_slice(&crc.to_le_bytes());
    assert_eq!(
        WalFrame::decode(&frame),
        Err(FrameError::InvalidRecordType(42))
    );
    appended_garbage(&frame);
}

#[test]
fn every_cut_point_of_the_last_transaction() {
    let (mut storage, wal, before, oracle) = torn_setup();
    let pages = pages_of(&mut storage);
    let full = wal.bytes().len();
    let boundaries = (before..full).filter(|len| {
        let offset = len - before;
        offset % 97 == 0 || offset % PAGE_FRAME < 40 || full - len < 40
    });
    for len in boundaries {
        let cut = MemoryWalBackend::from_bytes(wal.bytes()[..len].to_vec());
        let mut db = open(storage.clone(), cut, config(3, 4));
        verify(&mut db, &oracle);
    }
    assert!(pages_of(&mut storage) == pages);
}

#[test]
fn corruption_in_the_middle_of_the_log_drops_what_follows() {
    // Only overwrites after a checkpoint, with a pool that never evicts: the
    // database file is exactly the checkpoint.
    let config = config(4, 64);
    let (mut db, mut oracle) = seeded(config, 1..=8);
    db.checkpoint().unwrap();
    put_value(&mut db, &mut oracle, 2, b"kept".to_vec());
    let good = db.wal().len() as usize;
    db.insert(3, b"lost".to_vec()).unwrap();
    db.insert(4, b"also lost".to_vec()).unwrap();
    let (storage, wal) = db.into_backends();
    let mut bytes = wal.bytes().to_vec();
    bytes[good + BARE_FRAME + 30] ^= 0x10;
    let mut db = open(storage, MemoryWalBackend::from_bytes(bytes), config);
    verify(&mut db, &oracle);
    assert_eq!(db.wal().len() as usize, good + BARE_FRAME);
}

/// The fault injector damages the `COMMIT` frame itself.
fn corrupt_tail_fault(damage: Option<TailDamage>) {
    let config = config(3, 4);
    let (mut db, oracle) = seeded(config, 1..=5);
    match damage {
        Some(damage) => db.fault_injector_mut().arm_corrupt_tail(damage),
        None => db.fault_injector_mut().arm(FaultPoint::CorruptWalTail),
    }
    crashed(db.insert(6, value(6)));
    let db = recovered(db, config, &oracle);
    assert!(report(&db).corrupt_tail_detected);
    assert_eq!(report(&db).discarded_txs.len(), 1);
    still_works(db, config, oracle);
}

#[test]
fn fault_tears_the_commit_frame() {
    corrupt_tail_fault(None);
}

#[test]
fn fault_tears_most_of_the_commit_frame() {
    corrupt_tail_fault(Some(TailDamage::Truncate(BARE_FRAME - 1)));
}

#[test]
fn fault_flips_a_bit_of_the_commit_checksum() {
    corrupt_tail_fault(Some(TailDamage::FlipBit {
        from_end: 3,
        bit: 5,
    }));
}

#[test]
fn fault_flips_a_bit_of_the_commit_header() {
    corrupt_tail_fault(Some(TailDamage::FlipBit {
        from_end: BARE_FRAME,
        bit: 0,
    }));
}

#[test]
fn damaged_page_frame_reports_its_own_checksum() {
    let (storage, mut wal, _, _) = torn_setup();
    let end = wal.bytes().len() - BARE_FRAME;
    let stored = *wal.bytes()[..end].last_chunk::<FRAME_CRC_SIZE>().unwrap();
    // Damage the payload of the last page image; its checksum and the commit
    // after it stay.
    assert!(wal.flip_bit(BARE_FRAME + 100, 0));
    let db = open(storage, wal, config(3, 4));
    let damaged = *db.wal().history().last().unwrap();
    assert_eq!(damaged.record_type, WalRecordType::PageWrite);
    assert_eq!(damaged.crc32, u32::from_le_bytes(stored));
}

#[test]
fn damaged_frame_is_listed_in_the_history() {
    let (storage, mut wal, _, _) = torn_setup();
    assert!(wal.flip_bit(1, 0));
    let db = open(storage, wal, config(3, 4));
    let history = db.wal().history();
    let damaged = history.last().unwrap();
    assert!(!damaged.crc_valid && !damaged.synced);
    assert_eq!(damaged.record_type, WalRecordType::Commit);
    assert!(history[..history.len() - 1]
        .iter()
        .all(|e| e.crc_valid && e.synced));
}

/// Tears the tail after a commit that completed normally, checkpoint behind it
/// and nothing evicted: the database file must not depend on the lost
/// transaction.
fn damaged_after_normal_commit<T>(
    keys: i64,
    operation: impl FnOnce(&mut Db) -> Result<T>,
    damage: impl FnOnce(&mut MemoryWalBackend),
) {
    let config = config(3, 64);
    let (mut db, oracle) = seeded(config, 1..=keys);
    db.checkpoint().unwrap();
    operation(&mut db).unwrap();
    assert_eq!(db.pool().metrics().evictions, 0);
    let (storage, mut wal) = db.into_backends();
    damage(&mut wal);
    let mut db = open(storage, wal, config);
    assert!(report(&db).corrupt_tail_detected);
    verify(&mut db, &oracle);
    still_works(db, config, oracle);
}

#[test]
fn torn_commit_of_a_root_split_after_it_was_applied() {
    damaged_after_normal_commit(3, |db| db.insert(4, value(4)), |wal| wal.chop_tail(1));
}

#[test]
fn flipped_commit_of_a_root_split_after_it_was_applied() {
    damaged_after_normal_commit(
        3,
        |db| db.insert(4, value(4)),
        |wal| assert!(wal.flip_bit(1, 3)),
    );
}

#[test]
fn torn_commit_of_a_leaf_split_after_it_was_applied() {
    damaged_after_normal_commit(5, |db| db.insert(6, value(6)), |wal| wal.chop_tail(1));
}

#[test]
fn torn_commit_of_a_root_collapse_after_it_was_applied() {
    // Deleting down to two keys merges the two leaves and drops the root.
    damaged_after_normal_commit(
        4,
        |db| {
            db.begin()?;
            db.delete(1)?;
            db.delete(2)?;
            db.commit()
        },
        |wal| wal.chop_tail(1),
    );
}

// ---------------------------------------------------------------------------
// 4. Crash in the middle of a multi-page split or merge: all or nothing.
// ---------------------------------------------------------------------------

const MID: FaultPoint = FaultPoint::MidSplit;

#[test]
fn mid_leaf_split() {
    let config = config(3, 4);
    let (mut db, oracle) = seeded(config, 1..=5);
    let logged = db.wal().len() as usize;
    db.fault_injector_mut().arm(MID);
    crashed(db.insert(6, value(6)));
    let (storage, wal) = db.into_backends();
    // Some page images made it to the log, but not all, and no commit.
    let partial = wal.bytes().len() - logged - BARE_FRAME;
    assert!(partial >= PAGE_FRAME && partial.is_multiple_of(PAGE_FRAME));
    let mut db = open(storage, wal, config);
    verify(&mut db, &oracle);
    let pages = page_count(&db);
    db.insert(6, value(6)).unwrap();
    assert!(page_count(&db) > pages);
}

#[test]
fn mid_split_that_creates_the_first_internal_root() {
    let config = config(3, 4);
    let (db, oracle) = seeded(config, 1..=3);
    let mut db = crash_on(db, config, MID, &oracle, |db| db.insert(4, value(4)));
    assert_eq!(stats(&mut db).depth, 1);
    db.insert(4, value(4)).unwrap();
    assert_eq!(stats(&mut db).depth, 2);
}

#[test]
fn mid_cascading_split_max_keys_3() {
    cascading_split(3, MID);
}

#[test]
fn mid_cascading_split_max_keys_4() {
    cascading_split(4, MID);
}

/// Deletes `1, 2, ...` from a tree of `keys` keys until one delete satisfies
/// `matches`, and returns that key.
fn delete_matching(config: DbConfig, keys: i64, matches: fn(TreeStats, TreeStats) -> bool) -> i64 {
    let (mut db, _) = seeded(config, 1..=keys);
    (1..=keys)
        .find(|&key| {
            let before = stats(&mut db);
            db.delete(key).unwrap();
            matches(before, stats(&mut db))
        })
        .unwrap()
}

/// Crashes on the first delete that satisfies `matches`.
fn mid_delete(max_keys: u32, matches: fn(TreeStats, TreeStats) -> bool) {
    let config = config(max_keys, 4);
    let doomed = delete_matching(config, 30, matches);
    let (mut db, mut oracle) = seeded(config, 1..=30);
    for key in 1..doomed {
        remove(&mut db, &mut oracle, key);
    }
    let before = stats(&mut db);
    let mut db = crash_on(db, config, MID, &oracle, |db| db.delete(doomed));
    assert_eq!(stats(&mut db), before);
    remove(&mut db, &mut oracle, doomed);
    assert!(matches(before, stats(&mut db)));
    still_works(db, config, oracle);
}

fn merges_leaves(before: TreeStats, after: TreeStats) -> bool {
    after.leaf_nodes < before.leaf_nodes
}

fn merges_internals(before: TreeStats, after: TreeStats) -> bool {
    after.depth == before.depth && after.internal_nodes < before.internal_nodes
}

fn collapses_the_root(before: TreeStats, after: TreeStats) -> bool {
    after.depth < before.depth
}

#[test]
fn mid_delete_that_merges_leaves_max_keys_3() {
    mid_delete(3, merges_leaves);
}

#[test]
fn mid_delete_that_merges_leaves_max_keys_4() {
    mid_delete(4, merges_leaves);
}

#[test]
fn mid_delete_that_merges_internal_nodes() {
    mid_delete(3, merges_internals);
}

#[test]
fn mid_delete_that_collapses_the_root_max_keys_3() {
    mid_delete(3, collapses_the_root);
}

#[test]
fn mid_delete_that_collapses_the_root_max_keys_4() {
    mid_delete(4, collapses_the_root);
}

#[test]
fn mid_split_stays_armed_until_the_tree_restructures() {
    let config = config(4, 4);
    let (mut db, mut oracle) = seeded(config, [10]);
    db.fault_injector_mut().arm(MID);
    for key in [20, 30, 40] {
        put(&mut db, &mut oracle, key);
    }
    assert_eq!(db.fault_injector_mut().armed(), Some(MID));
    crashed(db.insert(50, value(50)));
    recovered(db, config, &oracle);
}

#[test]
fn mid_split_inside_a_multi_operation_transaction() {
    let config = config(3, 4);
    let (mut db, oracle) = seeded(config, 1..=4);
    db.begin().unwrap();
    for key in 5..=30 {
        db.insert(key, value(key)).unwrap();
    }
    db.fault_injector_mut().arm(MID);
    crashed(db.commit());
    recovered(db, config, &oracle);
}

#[test]
fn mid_split_with_a_single_frame_pool() {
    let config = config(3, 1);
    let key = key_reaching_depth(3, 4);
    let (db, oracle) = seeded(config, 1..key);
    let db = crash_on(db, config, MID, &oracle, |db| db.insert(key, value(key)));
    still_works(db, config, oracle);
}

/// Crashes on every insert and delete that restructures the tree, over a whole
/// build and teardown, redoing the operation after each recovery.
fn crash_on_every_restructure(max_keys: u32) {
    let config = config(max_keys, 2);
    let mut db = new_db(config);
    let mut oracle = Oracle::new();
    let mut crashes = 0;
    let inserts = (0..80).map(|i| (true, i * 37 % 80));
    let deletes = (0..80).map(|i| (false, i * 23 % 80));
    for (insert, key) in inserts.chain(deletes) {
        db.fault_injector_mut().arm(MID);
        let result = if insert {
            db.insert(key, value(key))
        } else {
            db.delete(key)
        };
        if matches!(result, Err(GlassError::SimulatedCrash(_))) {
            crashes += 1;
            db = recovered(db, config, &oracle);
            if insert {
                db.insert(key, value(key)).unwrap();
            } else {
                db.delete(key).unwrap();
            }
        } else {
            result.unwrap();
        }
        if insert {
            oracle.insert(key, value(key));
        } else {
            oracle.remove(&key);
        }
        verify(&mut db, &oracle);
    }
    assert!(crashes > 40, "only {crashes} restructurings");
}

#[test]
fn mid_every_restructure_max_keys_3() {
    crash_on_every_restructure(3);
}

#[test]
fn mid_every_restructure_max_keys_4() {
    crash_on_every_restructure(4);
}

// ---------------------------------------------------------------------------
// 5. Rollbacks, checkpoints, repeated crashes, eviction and real files.
// ---------------------------------------------------------------------------

#[test]
fn rollback_then_crash() {
    let config = config(3, 4);
    let (mut db, oracle) = seeded(config, 1..=10);
    let tx = db.begin().unwrap();
    for key in 11..=30 {
        db.insert(key, value(key)).unwrap();
    }
    db.delete(1).unwrap();
    db.rollback().unwrap();
    assert_eq!(
        db.wal().history().last().unwrap().record_type,
        WalRecordType::Rollback
    );
    verify(&mut db, &oracle);
    let db = recovered(db, config, &oracle);
    assert_eq!(report(&db).discarded_txs, [tx]);
    still_works(db, config, oracle);
}

#[test]
fn rollback_leaves_file_and_pool_untouched() {
    let config = config(3, 64);
    let (mut db, oracle) = seeded(config, 1..=10);
    db.checkpoint().unwrap();
    let frames = db.pool().frames_lru_order();
    let (mut storage, wal) = db.into_backends();
    let file = pages_of(&mut storage);

    let mut db = open(storage, wal, config);
    db.begin().unwrap();
    for key in 11..=30 {
        db.insert(key, value(key)).unwrap();
    }
    db.rollback().unwrap();
    assert!(db.pool().frames_lru_order().iter().all(|f| !f.dirty));
    assert!(db.pool().frames_lru_order().len() <= frames.len());
    let (mut storage, wal) = db.into_backends();
    assert!(pages_of(&mut storage) == file, "database file changed");
    verify(&mut open(storage, wal, config), &oracle);
}

#[test]
fn interleaved_commits_rollbacks_and_crash() {
    let config = config(3, 2);
    let mut db = new_db(config);
    let mut oracle = Oracle::new();
    for round in 0..12 {
        let base = round * 10;
        db.begin().unwrap();
        for key in base..base + 6 {
            db.insert(key, value(key)).unwrap();
        }
        if round % 3 == 0 {
            db.rollback().unwrap();
        } else {
            db.commit().unwrap();
            oracle.extend((base..base + 6).map(|k| (k, value(k))));
        }
        put(&mut db, &mut oracle, 1_000 + round);
        verify(&mut db, &oracle);
    }
    db.begin().unwrap();
    db.insert(5_000, value(1)).unwrap();
    let db = recovered(db, config, &oracle);
    assert_eq!(report(&db).discarded_txs.len(), 5);
}

#[test]
fn checkpoint_empties_the_log_and_survives_a_crash() {
    let config = config(3, 4);
    let (mut db, oracle) = seeded(config, 1..=25);
    db.checkpoint().unwrap();
    assert!(db.wal().is_empty());
    assert!(db.wal().history().iter().all(|e| e.checkpointed));
    let db = recovered(db, config, &oracle);
    assert_eq!(report(&db).replayed_pages, 0);
    assert!(report(&db).last_checkpoint_lsn > 0);
}

#[test]
fn checkpoint_then_new_writes_then_crash() {
    let config = config(3, 4);
    let (mut db, mut oracle) = seeded(config, 1..=15);
    db.checkpoint().unwrap();
    for key in 16..=30 {
        put(&mut db, &mut oracle, key);
    }
    remove(&mut db, &mut oracle, 2);
    oracle.insert(31, value(31));
    let db = crash_on(db, config, AFTER, &oracle, |db| db.insert(31, value(31)));
    assert_eq!(report(&db).replayed_txs.len(), 17);
}

#[test]
fn lsn_keeps_growing_after_checkpoint_and_reopen() {
    let config = config(3, 4);
    let (mut db, mut oracle) = seeded(config, 1..=6);
    db.checkpoint().unwrap();
    let checkpoint = db.pool().pager().header().last_checkpoint_lsn;
    let last_tx = db.wal().next_tx_id() - 1;

    // The log is empty here: only page 0 remembers the LSN.
    let db = recovered(db, config, &oracle);
    assert!(db.wal().next_lsn() > checkpoint);
    assert!(db.wal().next_tx_id() > last_tx);
    oracle.insert(7, value(7));
    let db = crash_on(db, config, AFTER, &oracle, |db| db.insert(7, value(7)));
    assert_eq!(report(&db).replayed_txs.len(), 1);
}

#[test]
fn checkpoint_is_refused_inside_a_transaction() {
    let config = config(3, 4);
    let (mut db, mut oracle) = seeded(config, 1..=5);
    db.begin().unwrap();
    put(&mut db, &mut oracle, 6);
    assert!(matches!(
        db.checkpoint(),
        Err(GlassError::ActiveTransaction)
    ));
    assert!(!db.wal().is_empty());
    db.commit().unwrap();
    db.checkpoint().unwrap();
    recovered(db, config, &oracle);
}

#[test]
fn repeated_crashes_with_recovery_in_between() {
    let config = config(3, 3);
    let mut db = new_db(config);
    let mut oracle = Oracle::new();
    let points = [BEFORE, AFTER, FaultPoint::CorruptWalTail, MID];
    for key in 0..60 {
        let point = points[key as usize % points.len()];
        db.fault_injector_mut().arm(point);
        match db.insert(key, value(key)) {
            Err(GlassError::SimulatedCrash(_)) => {
                if point == AFTER {
                    oracle.insert(key, value(key));
                }
                db = recovered(db, config, &oracle);
            }
            // `MidSplit` waits for a split.
            other => {
                assert_eq!((other.unwrap(), point), (None, MID));
                oracle.insert(key, value(key));
                db.fault_injector_mut().disarm();
            }
        }
    }
    recovered(db, config, &oracle);
}

#[test]
fn recovery_can_be_interrupted_and_repeated() {
    let config = config(3, 4);
    let (db, mut oracle) = seeded(config, 1..=20);
    oracle.insert(21, value(21));
    let db = crash_on(db, config, AFTER, &oracle, |db| db.insert(21, value(21)));
    let first = report(&db).clone();
    let db = recovered(db, config, &oracle);
    let db = recovered(db, config, &oracle);
    assert_eq!(report(&db), &first);
}

#[test]
fn crashed_database_refuses_further_work() {
    let (mut db, _) = seeded(config(3, 4), [1]);
    db.fault_injector_mut().arm(BEFORE);
    crashed(db.insert(2, value(2)));
    let poisoned = |r: Result<()>| assert!(matches!(r, Err(GlassError::Poisoned(_))), "{r:?}");
    poisoned(db.insert(3, value(3)).map(drop));
    poisoned(db.delete(1).map(drop));
    poisoned(db.get(1).map(drop));
    poisoned(db.scan_all().map(drop));
    poisoned(db.begin().map(drop));
    poisoned(db.commit());
    poisoned(db.rollback());
    poisoned(db.checkpoint());
    poisoned(db.assert_tree_invariants());
}

#[test]
fn transaction_misuse_is_reported() {
    let mut db = new_db(config(3, 4));
    assert!(matches!(db.commit(), Err(GlassError::NoActiveTransaction)));
    assert!(matches!(
        db.rollback(),
        Err(GlassError::NoActiveTransaction)
    ));
    db.begin().unwrap();
    assert!(db.in_transaction());
    assert!(matches!(db.begin(), Err(GlassError::ActiveTransaction)));
}

#[test]
fn rejected_value_leaves_no_trace() {
    let config = config(3, 4);
    let (mut db, mut oracle) = seeded(config, 1..=4);
    let huge = vec![0; PAGE_SIZE];
    assert!(matches!(
        db.insert(9, huge.clone()),
        Err(GlassError::EntryTooLarge { .. })
    ));
    assert!(!db.in_transaction());
    db.begin().unwrap();
    put(&mut db, &mut oracle, 5);
    assert!(db.insert(9, huge).is_err());
    assert!(db.in_transaction());
    db.commit().unwrap();
    recovered(db, config, &oracle);
}

#[test]
fn a_file_that_is_not_a_database_is_left_alone() {
    let mut storage = MemoryBackend::new();
    storage.write_page(0, &[7; PAGE_SIZE]).unwrap();
    let (_, wal, _, _) = torn_setup();
    let result = Database::open(storage, wal, config(3, 4));
    assert!(matches!(result, Err(GlassError::InvalidMagic)));
}

// --- Misbehaving backends --------------------------------------------------

/// Which call of a [`Faulty`] backend fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Failure {
    #[default]
    None,
    Read,
    Write,
    Sync,
    Truncate,
}

/// A backend whose operations can be made to fail from outside.
#[derive(Debug, Default)]
struct Faulty<B> {
    inner: B,
    failure: Rc<Cell<Failure>>,
}

impl<B> Faulty<B> {
    fn check(&self, operation: Failure) -> Result<()> {
        if self.failure.get() == operation {
            return Err(GlassError::Io(format!("injected {operation:?} failure")));
        }
        Ok(())
    }
}

impl<B: WalBackend> WalBackend for Faulty<B> {
    fn append(&mut self, bytes: &[u8]) -> Result<()> {
        if let Err(error) = self.check(Failure::Write) {
            // A short write leaves half of the bytes behind.
            self.inner.append(&bytes[..bytes.len() / 2])?;
            return Err(error);
        }
        self.inner.append(bytes)
    }
    fn read_all(&mut self) -> Result<Vec<u8>> {
        self.inner.read_all()
    }
    fn sync(&mut self) -> Result<()> {
        // Fails once, so that the cleanup can sync.
        if let Err(error) = self.check(Failure::Sync) {
            self.failure.set(Failure::None);
            return Err(error);
        }
        self.inner.sync()
    }
    fn truncate(&mut self, len: u64) -> Result<()> {
        self.check(Failure::Truncate)?;
        self.inner.truncate(len)
    }
    fn len(&self) -> u64 {
        self.inner.len()
    }
}

impl<B: StorageBackend> StorageBackend for Faulty<B> {
    fn read_page(&mut self, page_id: PageId, buf: &mut PageData) -> Result<()> {
        if page_id != 0 {
            self.check(Failure::Read)?;
        }
        self.inner.read_page(page_id, buf)
    }
    fn write_page(&mut self, page_id: PageId, data: &PageData) -> Result<()> {
        self.check(Failure::Write)?;
        self.inner.write_page(page_id, data)
    }
    fn sync(&mut self) -> Result<()> {
        self.check(Failure::Sync)?;
        self.inner.sync()
    }
    fn page_count(&self) -> u32 {
        self.inner.page_count()
    }
    fn truncate(&mut self, page_count: u32) -> Result<()> {
        self.check(Failure::Truncate)?;
        self.inner.truncate(page_count)
    }
}

type FaultyDb = Database<Faulty<MemoryBackend>, Faulty<MemoryWalBackend>>;

struct Rig {
    db: FaultyDb,
    storage: Rc<Cell<Failure>>,
    wal: Rc<Cell<Failure>>,
    oracle: Oracle,
}

fn rig(keys: i64) -> Rig {
    rig_with_capacity(keys, 4)
}

fn rig_with_capacity(keys: i64, capacity: usize) -> Rig {
    let storage = Faulty::<MemoryBackend>::default();
    let wal = Faulty::<MemoryWalBackend>::default();
    let (storage_failure, wal_failure) = (storage.failure.clone(), wal.failure.clone());
    let mut db = Database::open(storage, wal, config(3, capacity)).unwrap();
    let mut oracle = Oracle::new();
    for key in 1..=keys {
        put(&mut db, &mut oracle, key);
    }
    Rig {
        db,
        storage: storage_failure,
        wal: wal_failure,
        oracle,
    }
}

impl Rig {
    /// Reopens what is on "disk" with healthy backends.
    fn verify_after_reopen(self) {
        let (storage, wal) = self.db.into_backends();
        verify(
            &mut open(storage.inner, wal.inner, config(3, 4)),
            &self.oracle,
        );
    }
}

#[test]
fn failed_commit_sync_discards_the_transaction() {
    let mut rig = rig(5);
    rig.wal.set(Failure::Sync);
    assert!(matches!(rig.db.insert(6, value(6)), Err(GlassError::Io(_))));
    // Still usable, and later commits must not resurrect the failed one.
    verify(&mut rig.db, &rig.oracle);
    put(&mut rig.db, &mut rig.oracle, 7);
    rig.verify_after_reopen();
}

#[test]
fn short_log_write_is_cut_off_and_later_commits_survive() {
    let mut rig = rig(5);
    rig.db.begin().unwrap();
    rig.db.insert(6, value(6)).unwrap();
    rig.wal.set(Failure::Write);
    assert!(matches!(rig.db.commit(), Err(GlassError::Io(_))));
    rig.wal.set(Failure::None);
    put(&mut rig.db, &mut rig.oracle, 7);
    rig.verify_after_reopen();
}

#[test]
fn commit_is_in_doubt_when_the_log_cannot_be_undone() {
    let mut rig = rig(5);
    rig.db.begin().unwrap();
    rig.db.insert(6, value(6)).unwrap();
    // The commit fails after its `COMMIT` frame was appended, and the frame
    // cannot be removed.
    rig.wal.set(Failure::Truncate);
    rig.db.fault_injector_mut().arm(FaultPoint::CorruptWalTail);
    assert!(matches!(rig.db.commit(), Err(GlassError::Io(_))));
    assert!(matches!(rig.db.get(1), Err(GlassError::Poisoned(_))));
    // The intact frame is replayed: the transaction is there, as a whole.
    rig.oracle.insert(6, value(6));
    rig.verify_after_reopen();
}

#[test]
fn failure_applying_a_committed_transaction_is_recovered() {
    // One clean frame: applying the second page of the split has to evict the
    // first, and that write fails.
    let mut rig = rig_with_capacity(5, 1);
    rig.db.checkpoint().unwrap();
    rig.storage.set(Failure::Write);
    assert!(matches!(rig.db.insert(6, value(6)), Err(GlassError::Io(_))));
    assert!(matches!(rig.db.get(1), Err(GlassError::Poisoned(_))));
    rig.oracle.insert(6, value(6));
    rig.verify_after_reopen();
}

#[test]
fn failed_operation_inside_a_transaction_leaves_no_partial_split() {
    let storage = Faulty::<MemoryBackend>::default();
    let failure = storage.failure.clone();
    let mut db = Database::open(storage, MemoryWalBackend::new(), config(3, 1)).unwrap();
    let mut oracle = Oracle::new();
    for key in 1..=9 {
        put(&mut db, &mut oracle, key);
    }
    db.checkpoint().unwrap();
    db.begin().unwrap();
    put(&mut db, &mut oracle, 0);
    failure.set(Failure::Read);
    assert!(db.insert(10, value(10)).is_err());
    failure.set(Failure::None);
    verify(&mut db, &oracle);
    db.commit().unwrap();
    verify(&mut db, &oracle);
}

/// A checkpoint interrupted by `failure` on one backend.
fn interrupted_checkpoint(on_wal: bool, failure: Failure) {
    let mut rig = rig(12);
    let switch = if on_wal { &rig.wal } else { &rig.storage };
    switch.set(failure);
    assert!(rig.db.checkpoint().is_err());
    assert!(matches!(rig.db.get(1), Err(GlassError::Poisoned(_))));
    switch.set(Failure::None);
    let (storage, wal) = rig.db.into_backends();
    assert!(!wal.inner.bytes().is_empty(), "the log was lost");
    let mut db = open(storage.inner, wal.inner, config(3, 4));
    verify(&mut db, &rig.oracle);
    let mut oracle = rig.oracle;
    put(&mut db, &mut oracle, 100);
    recovered(db, config(3, 4), &oracle);
}

#[test]
fn checkpoint_interrupted_while_writing_pages() {
    interrupted_checkpoint(false, Failure::Write);
}

#[test]
fn checkpoint_interrupted_while_syncing_pages() {
    interrupted_checkpoint(false, Failure::Sync);
}

#[test]
fn checkpoint_interrupted_before_its_record() {
    interrupted_checkpoint(true, Failure::Write);
}

#[test]
fn checkpoint_interrupted_before_truncating_the_log() {
    interrupted_checkpoint(true, Failure::Truncate);
}

// --- The WAL rule ----------------------------------------------------------

/// Page images that are durable in the log, and writes that were not.
#[derive(Default)]
struct Ledger {
    durable: BTreeSet<(PageId, Vec<u8>)>,
    page_writes: usize,
    violations: Vec<PageId>,
}

struct SpyWal {
    inner: MemoryWalBackend,
    ledger: Rc<RefCell<Ledger>>,
}

impl WalBackend for SpyWal {
    fn append(&mut self, bytes: &[u8]) -> Result<()> {
        self.inner.append(bytes)
    }
    fn read_all(&mut self) -> Result<Vec<u8>> {
        self.inner.read_all()
    }
    fn sync(&mut self) -> Result<()> {
        self.inner.sync()?;
        let mut rest = self.inner.bytes();
        while let Ok((frame, len)) = WalFrame::decode(rest) {
            if frame.record_type == WalRecordType::PageWrite {
                let image = (frame.page_id, frame.payload);
                self.ledger.borrow_mut().durable.insert(image);
            }
            rest = &rest[len..];
        }
        Ok(())
    }
    fn truncate(&mut self, len: u64) -> Result<()> {
        self.inner.truncate(len)
    }
    fn len(&self) -> u64 {
        self.inner.len()
    }
}

struct SpyStorage {
    inner: MemoryBackend,
    ledger: Rc<RefCell<Ledger>>,
}

impl StorageBackend for SpyStorage {
    fn read_page(&mut self, page_id: PageId, buf: &mut PageData) -> Result<()> {
        self.inner.read_page(page_id, buf)
    }
    fn write_page(&mut self, page_id: PageId, data: &PageData) -> Result<()> {
        // Page 0 is also rewritten by checkpoints, which log no image.
        if page_id != 0 {
            let mut ledger = self.ledger.borrow_mut();
            ledger.page_writes += 1;
            if !ledger.durable.contains(&(page_id, data.to_vec())) {
                ledger.violations.push(page_id);
            }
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

fn wal_rule_with_capacity(capacity: usize) {
    let ledger = Rc::new(RefCell::new(Ledger::default()));
    let storage = SpyStorage {
        inner: MemoryBackend::new(),
        ledger: ledger.clone(),
    };
    let wal = SpyWal {
        inner: MemoryWalBackend::new(),
        ledger: ledger.clone(),
    };
    let mut db = Database::open(storage, wal, config(3, capacity)).unwrap();
    let mut oracle = Oracle::new();
    for key in 0..50 {
        put(&mut db, &mut oracle, key * 17 % 50);
        db.get(key / 2).unwrap();
        if key % 4 == 0 {
            remove(&mut db, &mut oracle, key * 17 % 50);
        }
    }
    db.begin().unwrap();
    for key in 100..140 {
        put(&mut db, &mut oracle, key);
    }
    db.commit().unwrap();
    assert!(db.pool().metrics().evictions > 0);
    assert!(db.pool().flushed_lsn() <= db.wal().last_synced_lsn());
    for frame in db.pool().frames_lru_order() {
        assert!(frame.page_lsn <= db.wal().last_synced_lsn());
    }
    verify(&mut db, &oracle);
    db.checkpoint().unwrap();
    verify(&mut db, &oracle);

    let ledger = ledger.borrow();
    assert!(ledger.page_writes > 50, "evictions wrote nothing");
    assert!(ledger.violations.is_empty(), "{:?}", ledger.violations);
}

#[test]
fn wal_rule_holds_with_a_single_frame_pool() {
    wal_rule_with_capacity(1);
}

#[test]
fn wal_rule_holds_with_a_small_pool() {
    wal_rule_with_capacity(3);
}

// --- Randomised ------------------------------------------------------------

fn random_workload(seed: u64, max_keys: u32, capacity: usize) {
    let mut rng = StdRng::seed_from_u64(seed);
    let config = config(max_keys, capacity);
    let mut db = new_db(config);
    let mut oracle = Oracle::new();
    let mut crashes = 0;
    for _ in 0..300 {
        let mut pending = oracle.clone();
        db.begin().unwrap();
        for _ in 0..rng.random_range(1..6) {
            let key = rng.random_range(0..120);
            if rng.random_bool(0.6) {
                let value = vec![rng.random(); rng.random_range(0..64)];
                db.insert(key, value.clone()).unwrap();
                pending.insert(key, value);
            } else {
                assert_eq!(db.delete(key).unwrap(), pending.remove(&key));
            }
        }
        match rng.random_range(0..12) {
            0 => db.rollback().unwrap(),
            fault @ 1..=4 => {
                let point = [BEFORE, AFTER, FaultPoint::CorruptWalTail, MID][fault - 1];
                db.fault_injector_mut().arm(point);
                match db.commit() {
                    Err(GlassError::SimulatedCrash(_)) => {
                        crashes += 1;
                        if point == AFTER {
                            oracle = pending;
                        }
                        db = recovered(db, config, &oracle);
                    }
                    other => {
                        other.unwrap();
                        oracle = pending;
                        db.fault_injector_mut().disarm();
                    }
                }
            }
            5 => {
                db.commit().unwrap();
                oracle = pending;
                db.checkpoint().unwrap();
            }
            _ => {
                db.commit().unwrap();
                oracle = pending;
            }
        }
    }
    assert!(crashes > 30);
    recovered(db, config, &oracle);
}

#[test]
fn random_workload_max_keys_3() {
    random_workload(1, 3, 2);
}

#[test]
fn random_workload_max_keys_4() {
    random_workload(2, 4, 1);
}

#[test]
fn random_workload_native_node_size() {
    random_workload(3, 340, 8);
}

// --- Real files ------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
mod files {
    use super::*;
    use crate::storage::test_support::TempFile;
    use crate::storage::FileBackend;

    struct Files {
        db: TempFile,
        wal: TempFile,
    }

    impl Files {
        fn new() -> Self {
            Self {
                db: TempFile::new(),
                wal: TempFile::new(),
            }
        }

        fn open(&self) -> Database<FileBackend, FileWalBackend> {
            Database::open(
                FileBackend::open(&self.db.0).unwrap(),
                FileWalBackend::open(&self.wal.0).unwrap(),
                config(3, 2),
            )
            .unwrap()
        }
    }

    fn crash_files(point: FaultPoint, committed: bool) {
        let files = Files::new();
        let mut oracle = Oracle::new();
        let mut db = files.open();
        for key in 1..=20 {
            put(&mut db, &mut oracle, key);
        }
        db.fault_injector_mut().arm(point);
        db.begin().unwrap();
        for key in 21..=30 {
            db.insert(key, value(key)).unwrap();
        }
        crashed(db.commit());
        if committed {
            oracle.extend((21..=30).map(|k| (k, value(k))));
        }
        drop(db.simulate_crash());
        let mut db = files.open();
        verify(&mut db, &oracle);
        put(&mut db, &mut oracle, 99);
        drop(db);
        verify(&mut files.open(), &oracle);
    }

    #[test]
    fn file_crash_before_commit() {
        crash_files(BEFORE, false);
    }

    #[test]
    fn file_crash_after_commit() {
        crash_files(AFTER, true);
    }

    #[test]
    fn file_crash_with_a_corrupt_tail() {
        crash_files(FaultPoint::CorruptWalTail, false);
    }

    #[test]
    fn file_crash_mid_split() {
        crash_files(MID, false);
    }

    #[test]
    fn file_checkpoint_then_crash() {
        let files = Files::new();
        let mut oracle = Oracle::new();
        let mut db = files.open();
        for key in 1..=30 {
            put(&mut db, &mut oracle, key);
        }
        db.checkpoint().unwrap();
        assert_eq!(std::fs::metadata(&files.wal.0).unwrap().len(), 0);
        for key in 1..=10 {
            remove(&mut db, &mut oracle, key);
        }
        drop(db);
        verify(&mut files.open(), &oracle);
    }
}
