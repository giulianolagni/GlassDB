use std::collections::BTreeMap;

use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use rand::{RngExt, SeedableRng};

use super::*;
use crate::config::DbConfig;
use crate::pager::{Pager, PAGE_TYPE_FREE};
use crate::storage::{MemoryBackend, PAGE_SIZE};

type Pool = BufferPool<MemoryBackend>;

fn open<S: StorageBackend>(storage: S, max_keys: u32, capacity: usize) -> BufferPool<S> {
    let config = DbConfig {
        max_keys_per_node: max_keys,
        buffer_pool_capacity: capacity,
    };
    BufferPool::new(Pager::open(storage, &config).unwrap(), capacity).unwrap()
}

fn pool(max_keys: u32) -> Pool {
    open(MemoryBackend::new(), max_keys, 8)
}

fn put<S: StorageBackend>(pool: &mut BufferPool<S>, key: i64, len: usize) {
    BTree::insert(pool, key, vec![key as u8; len]).unwrap();
}

fn with_keys(max_keys: u32, keys: impl IntoIterator<Item = i64>) -> Pool {
    let mut pool = pool(max_keys);
    for key in keys {
        put(&mut pool, key, 2);
    }
    check(&mut pool);
    pool
}

fn keys<S: StorageBackend>(pool: &mut BufferPool<S>) -> Vec<i64> {
    let all = BTree::scan_all(pool).unwrap();
    all.into_iter().map(|(key, _)| key).collect()
}

/// Ids in the freelist, head first.
fn free_pages<S: StorageBackend>(pool: &mut BufferPool<S>) -> Vec<PageId> {
    let mut free = Vec::new();
    let mut next = pool.pager().header().freelist_head;
    while next != 0 {
        let page = pool.pager_mut().read_page(next).unwrap();
        assert_eq!(page[0], PAGE_TYPE_FREE);
        free.push(next);
        assert!(free.len() < pool.pager().header().page_count as usize);
        next = u32::from_le_bytes([page[8], page[9], page[10], page[11]]);
    }
    free
}

fn assert_unpinned<S: StorageBackend>(pool: &BufferPool<S>) {
    assert!(pool.frames_lru_order().iter().all(|f| f.pin_count == 0));
}

/// Invariants hold and every page is either in the tree or in the freelist.
fn check<S: StorageBackend>(pool: &mut BufferPool<S>) {
    assert_tree_invariants(pool).unwrap();
    let stats = tree_stats(pool).unwrap();
    let used = stats.internal_nodes + stats.leaf_nodes;
    let free = free_pages(pool).len() as u32;
    assert_eq!(
        used + free + 1,
        pool.pager().header().page_count,
        "leaked page"
    );
}

/// Compact picture of the tree: `{[1 2] 3 [3 4]}` is a root with key 3.
fn shape(pool: &mut Pool) -> String {
    fn render(pool: &mut Pool, page_id: PageId) -> String {
        match read_node(pool, page_id).unwrap() {
            Node::Leaf(leaf) => {
                let keys: Vec<String> = leaf.entries.iter().map(|(k, _)| k.to_string()).collect();
                format!("[{}]", keys.join(" "))
            }
            Node::Internal(node) => {
                let mut out = format!("{{{}", render(pool, node.children[0]));
                for (key, &child) in node.keys.iter().zip(&node.children[1..]) {
                    out += &format!(" {key} {}", render(pool, child));
                }
                out + "}"
            }
        }
    }
    match pool.pager().header().root_page_id {
        0 => "empty".to_owned(),
        root => render(pool, root),
    }
}

fn delete_all(pool: &mut Pool, doomed: impl IntoIterator<Item = i64>) {
    for key in doomed {
        assert!(BTree::delete(pool, key).unwrap().is_some(), "key {key}");
        check(pool);
    }
}

#[test]
fn empty_tree() {
    let mut pool = pool(3);
    assert_eq!(BTree::get(&mut pool, 1).unwrap(), None);
    assert_eq!(BTree::delete(&mut pool, 1).unwrap(), None);
    assert!(BTree::range_scan(&mut pool, 0, 10).unwrap().is_empty());
    assert!(BTree::scan_all(&mut pool).unwrap().is_empty());
    assert_tree_invariants(&mut pool).unwrap();
    assert_eq!(tree_stats(&mut pool).unwrap(), TreeStats::default());
    assert_eq!(pool.pager().header().page_count, 1);
}

#[test]
fn first_split_creates_a_root() {
    let mut pool = with_keys(3, 1..=3);
    assert_eq!(shape(&mut pool), "[1 2 3]");
    put(&mut pool, 4, 2);
    assert_eq!(shape(&mut pool), "{[1 2] 3 [3 4]}");
    assert_eq!(pool.pager().header().root_page_id, 3);
    let Node::Leaf(left) = read_node(&mut pool, 1).unwrap() else {
        panic!("page 1 should be a leaf");
    };
    assert_eq!((left.parent, left.next_leaf), (3, 2));
}

#[test]
fn inserts_in_any_order_build_deep_trees() {
    let mut mixed: Vec<i64> = (0..400).collect();
    mixed.shuffle(&mut StdRng::seed_from_u64(1));
    let orders = [(0..400).collect(), (0..400).rev().collect(), mixed];

    for max_keys in [2, 3, 4, 16] {
        for order in &orders {
            let mut pool = pool(max_keys);
            for (count, &key) in order.iter().enumerate() {
                assert_eq!(BTree::insert(&mut pool, key, vec![1]).unwrap(), None);
                if count % 37 == 0 {
                    check(&mut pool);
                }
            }
            check(&mut pool);
            let stats = tree_stats(&mut pool).unwrap();
            assert!(stats.depth >= 3, "depth {}", stats.depth);
            assert_eq!(stats.entries, 400);
            assert_eq!(keys(&mut pool), (0..400).collect::<Vec<_>>());
            for key in 0..400 {
                assert_eq!(BTree::get(&mut pool, key).unwrap(), Some(vec![1]));
            }
            assert_eq!(BTree::get(&mut pool, 400).unwrap(), None);
        }
    }
}

#[test]
fn works_with_a_single_frame() {
    let mut pool = open(MemoryBackend::new(), 3, 1);
    for key in 0..200 {
        put(&mut pool, key, 5);
    }
    check(&mut pool);
    for key in 0..200 {
        assert!(BTree::delete(&mut pool, key).unwrap().is_some());
    }
    check(&mut pool);
    assert_eq!(shape(&mut pool), "empty");
}

#[test]
fn upsert_returns_the_old_value() {
    let mut pool = pool(8);
    for key in 1..=3 {
        put(&mut pool, key, 1300);
    }
    let old = |len: usize| Some(vec![2u8; len]);
    let mut replace = |len: usize| BTree::insert(&mut pool, 2, vec![2; len]).unwrap();
    assert_eq!(replace(1300), old(1300));
    assert_eq!(replace(10), old(1300));
    assert_eq!(replace(2000), old(10));
    assert_eq!(shape(&mut pool), "{[1] 2 [2 3]}");
    assert_eq!(BTree::get(&mut pool, 2).unwrap(), old(2000));
    check(&mut pool);
}

#[test]
fn insert_between_large_values_splits_in_three() {
    let mut pool = pool(3);
    put(&mut pool, 1, 2000);
    put(&mut pool, 3, 2000);
    put(&mut pool, 2, 4000);
    assert_eq!(shape(&mut pool), "{[1] 2 [2] 3 [3]}");
    check(&mut pool);
    assert_eq!(keys(&mut pool), [1, 2, 3]);
}

#[test]
fn upsert_between_large_values_splits_in_three() {
    let mut pool = pool(3);
    put(&mut pool, 1, 2000);
    put(&mut pool, 2, 10);
    put(&mut pool, 3, 2000);
    assert_eq!(shape(&mut pool), "[1 2 3]");
    let old = BTree::insert(&mut pool, 2, vec![9; 4000]).unwrap();
    assert_eq!(old, Some(vec![2; 10]));
    assert_eq!(shape(&mut pool), "{[1] 2 [2] 3 [3]}");
    check(&mut pool);
}

#[test]
fn three_way_split_under_a_full_parent_splits_the_parent() {
    let mut pool = pool(2);
    for key in [10, 30, 40, 50] {
        put(&mut pool, key, 2000);
    }
    assert_eq!(shape(&mut pool), "{[10] 30 [30] 40 [40 50]}");
    put(&mut pool, 45, 4000);
    assert_eq!(
        shape(&mut pool),
        "{{[10] 30 [30] 40 [40]} 45 {[45] 50 [50]}}"
    );
    check(&mut pool);
}

#[test]
fn oversized_value_is_rejected_without_changes() {
    let mut pool = with_keys(3, 1..=10);
    let before = (shape(&mut pool), pool.pager().header().page_count);
    let result = BTree::insert(&mut pool, 5, vec![0; MAX_VALUE_LEN + 1]);
    assert!(matches!(
        result,
        Err(GlassError::EntryTooLarge {
            len: 4069,
            max: 4068
        })
    ));
    assert_eq!((shape(&mut pool), pool.pager().header().page_count), before);
    assert_eq!(BTree::get(&mut pool, 5).unwrap(), Some(vec![5; 2]));
    put(&mut pool, 5, MAX_VALUE_LEN);
    check(&mut pool);
}

#[test]
fn native_nodes_split_by_size() {
    let config = DbConfig::default();
    let mut pool = open(MemoryBackend::new(), config.max_keys_per_node, 8);
    // Empty values: more entries fit by bytes than the key limit allows.
    for key in 0..1000 {
        put(&mut pool, key, 0);
    }
    for key in 1000..1200 {
        put(&mut pool, key, 500);
    }
    check(&mut pool);
    assert_eq!(keys(&mut pool).len(), 1200);
}

#[test]
fn range_scan_bounds() {
    let mut pool = with_keys(3, (0..30).map(|i| i * 10));
    let mut range = |start, end| -> Vec<i64> {
        let found = BTree::range_scan(&mut pool, start, end).unwrap();
        found.into_iter().map(|(key, _)| key).collect()
    };
    assert_eq!(range(50, 120), [50, 60, 70, 80, 90, 100, 110, 120]);
    assert_eq!(range(51, 119), [60, 70, 80, 90, 100, 110]);
    assert_eq!(range(100, 100), [100]);
    assert!(range(101, 109).is_empty());
    assert_eq!(range(-100, 10), [0, 10]);
    assert_eq!(range(280, 9999), [280, 290]);
    assert!(range(-100, -1).is_empty());
    assert!(range(291, 999).is_empty());
    assert!(range(120, 50).is_empty());
    assert_eq!(range(i64::MIN, i64::MAX).len(), 30);
}

#[test]
fn extreme_keys() {
    let extremes = [i64::MAX, 0, i64::MIN, -1, i64::MAX - 1, i64::MIN + 1];
    let mut pool = with_keys(2, extremes);
    let mut sorted = extremes.to_vec();
    sorted.sort_unstable();
    assert_eq!(keys(&mut pool), sorted);
    let top = BTree::range_scan(&mut pool, i64::MAX, i64::MAX).unwrap();
    assert_eq!(top.len(), 1);
    delete_all(&mut pool, extremes);
}

#[test]
fn delete_missing_key_changes_nothing() {
    let mut pool = with_keys(3, 1..=4);
    assert_eq!(BTree::delete(&mut pool, 99).unwrap(), None);
    assert_eq!(shape(&mut pool), "{[1 2] 3 [3 4]}");
}

#[test]
fn leaf_borrows_from_the_right() {
    let mut pool = with_keys(3, 1..=4);
    delete_all(&mut pool, [1, 2]);
    assert_eq!(shape(&mut pool), "{[3] 4 [4]}");
    assert!(free_pages(&mut pool).is_empty());
}

#[test]
fn leaf_borrows_from_the_left() {
    let mut pool = with_keys(3, 1..=4);
    delete_all(&mut pool, [4, 3]);
    assert_eq!(shape(&mut pool), "{[1] 2 [2]}");
    assert!(free_pages(&mut pool).is_empty());
}

#[test]
fn leaf_merges_into_the_left() {
    let mut pool = with_keys(3, 1..=6);
    assert_eq!(shape(&mut pool), "{[1 2] 3 [3 4] 5 [5 6]}");
    delete_all(&mut pool, [4, 5, 6]);
    assert_eq!(shape(&mut pool), "{[1 2] 3 [3]}");
    assert_eq!(free_pages(&mut pool), [4]);
}

#[test]
fn leaf_merges_with_the_right() {
    let mut pool = with_keys(3, 1..=6);
    delete_all(&mut pool, [3, 2, 1]);
    assert_eq!(shape(&mut pool), "{[4] 5 [5 6]}");
    assert_eq!(free_pages(&mut pool), [2]);
}

#[test]
fn root_collapses_onto_its_only_child() {
    let mut pool = with_keys(3, 1..=4);
    delete_all(&mut pool, [2, 3, 4]);
    assert_eq!(shape(&mut pool), "[1]");
    assert_eq!(pool.pager().header().root_page_id, 1);
    assert_eq!(free_pages(&mut pool), [3, 2]);
}

const TEN: &str = "{{[1 2] 3 [3 4] 5 [5 6]} 7 {[7 8] 9 [9 10]}}";

#[test]
fn internal_borrows_from_the_left() {
    let mut pool = with_keys(3, 1..=10);
    assert_eq!(shape(&mut pool), TEN);
    delete_all(&mut pool, [8, 10, 9]);
    assert_eq!(shape(&mut pool), "{{[1 2] 3 [3 4]} 5 {[5 6] 7 [7]}}");
}

#[test]
fn internal_borrows_from_the_right() {
    let mut pool = with_keys(3, 1..=12);
    delete_all(&mut pool, [2, 4, 3, 5, 6]);
    assert_eq!(shape(&mut pool), "{{[1] 7 [7 8]} 9 {[9 10] 11 [11 12]}}");
}

#[test]
fn internal_merges_into_the_left() {
    let mut pool = with_keys(3, 1..=10);
    delete_all(&mut pool, [2, 4, 6, 5, 8, 10, 9]);
    assert_eq!(shape(&mut pool), "{[1] 3 [3] 7 [7]}");
    assert_eq!(free_pages(&mut pool).len(), 4);
}

#[test]
fn internal_merges_with_the_right() {
    let mut pool = with_keys(3, 1..=10);
    delete_all(&mut pool, [2, 4, 6, 1, 3]);
    assert_eq!(shape(&mut pool), "{[5] 7 [7 8] 9 [9 10]}");
}

#[test]
fn deleting_everything_frees_every_page() {
    for max_keys in [2, 3, 4, 7] {
        let mut order: Vec<i64> = (0..300).collect();
        let mut pool = with_keys(max_keys, order.iter().copied());
        order.shuffle(&mut StdRng::seed_from_u64(u64::from(max_keys)));
        delete_all(&mut pool, order);
        assert_eq!(pool.pager().header().root_page_id, 0);
        let pages = pool.pager().header().page_count;
        assert_eq!(free_pages(&mut pool).len() as u32, pages - 1);
        // Freed pages are reused rather than growing the database.
        for key in 0..300 {
            put(&mut pool, key, 2);
        }
        assert_eq!(pool.pager().header().page_count, pages);
    }
}

#[test]
fn leaf_stays_underfull_when_large_values_block_rebalancing() {
    let mut pool = pool(4);
    for key in 1..=3 {
        put(&mut pool, key, 3000);
    }
    put(&mut pool, 4, 10);
    assert_eq!(shape(&mut pool), "{[1] 2 [2] 3 [3 4]}");
    // [3] is below the minimum of 2, cannot borrow and cannot merge.
    delete_all(&mut pool, [4]);
    assert_eq!(shape(&mut pool), "{[1] 2 [2] 3 [3]}");
    delete_all(&mut pool, [2]);
    assert_eq!(keys(&mut pool), [1, 3]);
}

fn assert_survives_reopen<S: StorageBackend>(mut pool: BufferPool<S>, reopen: impl FnOnce(S) -> S) {
    let mut oracle = BTreeMap::new();
    for key in 0..500 {
        let value = vec![key as u8; (key as usize * 7) % 300];
        BTree::insert(&mut pool, key, value.clone()).unwrap();
        oracle.insert(key, value);
    }
    for key in (0..500).step_by(3) {
        BTree::delete(&mut pool, key).unwrap();
        oracle.remove(&key);
    }
    pool.sync().unwrap();
    let root = pool.pager().header().root_page_id;
    let storage = reopen(pool.into_pager().into_storage());

    // The persisted `max_keys_per_node` wins over the default.
    let mut pool = open(storage, DbConfig::default().max_keys_per_node, 4);
    assert_eq!(pool.pager().header().max_keys_per_node, 4);
    assert_eq!(pool.pager().header().root_page_id, root);
    check(&mut pool);
    let expected: Vec<_> = oracle.into_iter().collect();
    assert_eq!(BTree::scan_all(&mut pool).unwrap(), expected);
}

#[test]
fn persists_in_memory_backend() {
    assert_survives_reopen(pool(4), |storage| storage);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn persists_in_file_backend() {
    use crate::storage::test_support::TempFile;
    use crate::storage::FileBackend;

    let temp = TempFile::new();
    let backend = FileBackend::open(&temp.0).unwrap();
    assert_survives_reopen(open(backend, 4, 8), |old| {
        drop(old);
        FileBackend::open(&temp.0).unwrap()
    });
}

/// Memory backend that fails every access once its budget runs out.
#[derive(Default)]
struct FaultyBackend {
    inner: MemoryBackend,
    budget: Option<u32>,
}

impl FaultyBackend {
    fn spend(&mut self) -> Result<()> {
        match &mut self.budget {
            Some(0) => Err(GlassError::Io("injected".to_owned())),
            Some(left) => {
                *left -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }
}

impl StorageBackend for FaultyBackend {
    fn read_page(&mut self, page_id: PageId, buf: &mut PageData) -> Result<()> {
        self.spend()?;
        self.inner.read_page(page_id, buf)
    }
    fn write_page(&mut self, page_id: PageId, data: &PageData) -> Result<()> {
        self.spend()?;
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

#[test]
fn io_errors_never_leak_pins() {
    type Operation = fn(&mut BufferPool<FaultyBackend>) -> Result<()>;
    let operations: [Operation; 4] = [
        // Splits up to a new root.
        |pool| BTree::insert(pool, 1000, vec![0; 3000]).map(drop),
        // Borrows and merges.
        |pool| (0..27).try_for_each(|key| BTree::delete(pool, key).map(drop)),
        |pool| BTree::get(pool, 13).map(drop),
        |pool| BTree::range_scan(pool, 0, 100).map(drop),
    ];
    for operation in operations {
        for capacity in [1, 4] {
            // Fail at the first access, then at the second, and so on.
            for budget in 0.. {
                let mut pool = open(FaultyBackend::default(), 3, capacity);
                for key in 0..27 {
                    put(&mut pool, key, 2);
                }
                pool.flush_all().unwrap();
                pool.pager_mut().storage_mut().budget = Some(budget);
                let result = operation(&mut pool);
                assert_unpinned(&pool);
                match result {
                    Ok(()) => break,
                    Err(error) => assert!(matches!(error, GlassError::Io(_)), "{error}"),
                }
            }
        }
    }
}

fn patch(pool: &mut Pool, page_id: PageId, offset: usize, bytes: &[u8]) -> PageData {
    let page = pool.fetch_page_mut(page_id).unwrap();
    let original = *page;
    page[offset..offset + bytes.len()].copy_from_slice(bytes);
    pool.unpin_page(page_id, true).unwrap();
    original
}

#[test]
fn invariants_detect_corruption() {
    let mut pool = with_keys(3, 1..=4);
    // Page 1 is the left leaf [1 2], page 2 the right one, page 3 the root.
    let cases: [(PageId, usize, &[u8]); 7] = [
        (1, 4, &[2]),                 // wrong parent
        (1, 8, &[0]),                 // broken leaf chain
        (2, 8, &[1]),                 // chain does not end
        (1, 16, &9i64.to_le_bytes()), // unordered and out of range
        (3, 20, &1i64.to_le_bytes()), // separator below the left keys
        (3, 16, &[2]),                // child referenced twice
        (3, 16, &[200]),              // child out of bounds
    ];
    for (page_id, offset, bytes) in cases {
        let original = patch(&mut pool, page_id, offset, bytes);
        let result = assert_tree_invariants(&mut pool);
        assert!(
            matches!(result, Err(GlassError::CorruptPage(_))),
            "page {page_id} offset {offset}: {result:?}"
        );
        assert_unpinned(&pool);
        patch(&mut pool, page_id, 0, &original);
        assert_tree_invariants(&mut pool).unwrap();
    }

    pool.fetch_page(1).unwrap();
    assert!(matches!(
        assert_tree_invariants(&mut pool),
        Err(GlassError::PagePinned(1))
    ));
}

#[test]
fn operations_report_corrupt_pages_without_leaking_pins() {
    let mut pool = with_keys(3, 1..=4);
    patch(&mut pool, 1, 0, &[0xFF; PAGE_SIZE]);
    assert!(matches!(
        BTree::get(&mut pool, 1),
        Err(GlassError::CorruptPage(_))
    ));
    assert!(BTree::insert(&mut pool, 1, Vec::new()).is_err());
    assert!(BTree::delete(&mut pool, 1).is_err());
    assert!(BTree::scan_all(&mut pool).is_err());
    assert_unpinned(&pool);
}

#[test]
fn cycles_are_errors_instead_of_hangs() {
    let mut pool = with_keys(3, 1..=4);
    // The last leaf points back to the first.
    let original = patch(&mut pool, 2, 8, &[1]);
    assert!(matches!(
        BTree::scan_all(&mut pool),
        Err(GlassError::CorruptPage(_))
    ));
    patch(&mut pool, 2, 0, &original);
    // The root is its own child.
    patch(&mut pool, 3, 16, &[3]);
    assert!(matches!(
        BTree::get(&mut pool, 1),
        Err(GlassError::CorruptPage(_))
    ));
    assert_unpinned(&pool);
}

fn random_value(rng: &mut StdRng) -> Vec<u8> {
    let len = if rng.random_bool(0.1) {
        rng.random_range(1000..=MAX_VALUE_LEN)
    } else {
        rng.random_range(0..32)
    };
    vec![rng.random(); len]
}

/// Random operations checked one by one against `BTreeMap`. Phases that
/// mostly insert alternate with phases that mostly delete.
fn fuzz(max_keys: u32, capacity: usize, operations: u32, seed: u64) {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut pool = open(MemoryBackend::new(), max_keys, capacity);
    let mut oracle = BTreeMap::new();
    let mut deepest = 0;

    for step in 0..operations {
        let growing = (step / 1000) % 2 == 0;
        let (insert, delete) = if growing { (60, 10) } else { (20, 50) };
        let roll = rng.random_range(0..100);
        let key = rng.random_range(-300..300i64);
        let context = format!("max {max_keys}, seed {seed}, step {step}, key {key}");

        if roll < insert {
            let value = random_value(&mut rng);
            let got = BTree::insert(&mut pool, key, value.clone()).unwrap();
            assert_eq!(got, oracle.insert(key, value), "insert: {context}");
        } else if roll < insert + delete {
            let got = BTree::delete(&mut pool, key).unwrap();
            assert_eq!(got, oracle.remove(&key), "delete: {context}");
        } else if roll < insert + delete + 20 {
            let got = BTree::get(&mut pool, key).unwrap();
            assert_eq!(got.as_ref(), oracle.get(&key), "get: {context}");
        } else {
            let end = key + rng.random_range(-10..80);
            let got = BTree::range_scan(&mut pool, key, end).unwrap();
            let expected: Vec<(i64, Vec<u8>)> = if key > end {
                Vec::new()
            } else {
                let range = oracle.range(key..=end);
                range.map(|(k, v)| (*k, v.clone())).collect()
            };
            assert_eq!(got, expected, "range_scan to {end}: {context}");
        }
        assert_unpinned(&pool);

        if step % 250 == 249 {
            check(&mut pool);
            deepest = deepest.max(tree_stats(&mut pool).unwrap().depth);
        }
    }

    check(&mut pool);
    let expected: Vec<_> = oracle.clone().into_iter().collect();
    assert_eq!(BTree::scan_all(&mut pool).unwrap(), expected);
    assert!(deepest >= 3, "tree only reached depth {deepest}");
    assert!(pool.metrics().evictions > 0);

    for (step, (key, value)) in oracle.into_iter().enumerate() {
        assert_eq!(BTree::delete(&mut pool, key).unwrap(), Some(value));
        if step % 50 == 0 {
            check(&mut pool);
        }
    }
    check(&mut pool);
    assert_eq!(pool.pager().header().root_page_id, 0);
}

#[test]
fn fuzz_max_keys_3() {
    fuzz(3, 8, 10_000, 0x0003);
}

#[test]
fn fuzz_max_keys_4() {
    fuzz(4, 8, 10_000, 0x0004);
}

#[test]
fn fuzz_max_keys_16() {
    fuzz(16, 8, 10_000, 0x0016);
}

#[test]
fn fuzz_small_pools_and_even_minimum() {
    fuzz(2, 4, 4_000, 0x0002);
    fuzz(5, 4, 4_000, 0x0005);
}
