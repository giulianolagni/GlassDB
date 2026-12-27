//! End to end SQL tests.

use crate::catalog::{ColumnType, SqlValue};
use crate::config::DbConfig;
use crate::db::Database;
use crate::error::GlassError;
use crate::storage::MemoryBackend;
use crate::wal::{FaultPoint, MemoryWalBackend};

type Db = Database<MemoryBackend, MemoryWalBackend>;

const CREATE: &str = "CREATE TABLE users (id INT PRIMARY KEY, name TEXT, active BOOL)";

fn open(storage: MemoryBackend, wal: MemoryWalBackend) -> Db {
    Database::open(storage, wal, DbConfig::didactic()).unwrap()
}

fn empty() -> Db {
    open(MemoryBackend::new(), MemoryWalBackend::new())
}

fn run(db: &mut Db, sql: &str) {
    db.execute(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
}

fn fail(db: &mut Db, sql: &str) -> GlassError {
    match db.execute(sql) {
        Ok(result) => panic!("{sql} should fail, got {result:?}"),
        Err(error) => error,
    }
}

fn insert(db: &mut Db, id: i64) {
    run(
        db,
        &format!("INSERT INTO users VALUES ({id}, 'u{id}', TRUE)"),
    );
}

/// A table holding `ids`.
fn with_rows(ids: impl IntoIterator<Item = i64>) -> Db {
    let mut db = empty();
    run(&mut db, CREATE);
    for id in ids {
        insert(&mut db, id);
    }
    db
}

fn ids(db: &mut Db, sql: &str) -> Vec<i64> {
    db.execute(sql)
        .unwrap()
        .rows
        .iter()
        .map(|row| match row[0] {
            SqlValue::Int(id) => id,
            _ => panic!("id expected, got {row:?}"),
        })
        .collect()
}

fn all(db: &mut Db) -> Vec<i64> {
    ids(db, "SELECT * FROM users")
}

fn text(value: &str) -> SqlValue {
    SqlValue::Text(value.to_owned())
}

#[test]
fn create_table_persists_the_schema_across_checkpoint_and_reopen() {
    let mut db = empty();
    run(&mut db, CREATE);
    let schema = db.schema().cloned().unwrap();
    assert_eq!(schema.name, "users");
    assert_eq!(schema.columns[1].col_type, ColumnType::Text);
    assert!(schema.columns[0].is_primary_key);

    run(&mut db, "CHECKPOINT");
    let (storage, wal) = db.into_backends();
    assert!(wal.bytes().is_empty());
    let mut db = open(storage, wal);
    assert_eq!(db.schema(), Some(&schema));
    assert!(matches!(
        fail(&mut db, CREATE),
        GlassError::TableAlreadyExists(_)
    ));
}

#[test]
fn schema_and_rows_survive_a_crash_without_any_checkpoint() {
    // Enough rows to split the root and rewrite page 0 several times: each of
    // those images must carry the catalog, which is not yet in the file.
    let mut db = with_rows(1..=30);
    let schema = db.schema().cloned();
    db.simulate_crash().unwrap();
    assert_eq!(db.schema(), None, "the stored page 0 predates the table");
    db.recover().unwrap();
    assert_eq!(db.schema().cloned(), schema);
    assert_eq!(all(&mut db), (1..=30).collect::<Vec<_>>());
    db.assert_tree_invariants().unwrap();

    // Also through a fresh open.
    let (storage, wal) = db.into_backends();
    let mut db = open(storage, wal);
    assert_eq!(db.schema().cloned(), schema);
    assert_eq!(all(&mut db).len(), 30);
}

#[test]
fn create_table_follows_its_transaction() {
    let mut db = empty();
    run(&mut db, "BEGIN");
    run(&mut db, CREATE);
    insert(&mut db, 1);
    assert_eq!(all(&mut db), [1]);
    run(&mut db, "ROLLBACK");
    assert_eq!(db.schema(), None);
    assert!(matches!(
        fail(&mut db, "SELECT * FROM users"),
        GlassError::TableNotFound(_)
    ));

    run(&mut db, "BEGIN");
    run(&mut db, CREATE);
    assert!(matches!(
        fail(&mut db, CREATE),
        GlassError::TableAlreadyExists(_)
    ));
    run(&mut db, "COMMIT");
    db.simulate_crash().unwrap();
    db.recover().unwrap();
    assert!(db.schema().is_some());
}

#[test]
fn invalid_tables_and_rows_are_rejected_without_logging() {
    let mut db = empty();
    for sql in [
        "CREATE TABLE t (a INT, b TEXT)",
        "CREATE TABLE t (a TEXT PRIMARY KEY)",
        "CREATE TABLE t (a INT PRIMARY KEY, b INT PRIMARY KEY)",
        "CREATE TABLE t (a INT PRIMARY KEY, A TEXT)",
    ] {
        assert!(
            matches!(fail(&mut db, sql), GlassError::InvalidSchema(_)),
            "{sql}"
        );
    }
    let long = "c".repeat(5000);
    assert!(matches!(
        fail(&mut db, &format!("CREATE TABLE t ({long} INT PRIMARY KEY)")),
        GlassError::CatalogTooLarge { .. }
    ));
    assert_eq!(db.wal().len(), 0);

    run(&mut db, CREATE);
    assert!(matches!(
        fail(&mut db, "CREATE TABLE other (id INT PRIMARY KEY)"),
        GlassError::TableAlreadyExists(_)
    ));
    let logged = db.wal().len();
    for sql in [
        "INSERT INTO users VALUES ('1', 'a', TRUE)",
        "INSERT INTO users VALUES (1, 2, TRUE)",
        "INSERT INTO users VALUES (1, 'a', 0)",
        "SELECT * FROM users WHERE id = 'x'",
        "DELETE FROM users WHERE id = TRUE",
    ] {
        assert!(
            matches!(fail(&mut db, sql), GlassError::TypeMismatch { .. }),
            "{sql}"
        );
    }
    for sql in [
        "INSERT INTO users VALUES (1, 'a')",
        "INSERT INTO users VALUES (1, 'a', TRUE, 4)",
        "INSERT INTO users (id, name) VALUES (1, 'a')",
        "INSERT INTO users (id, name) VALUES (1)",
    ] {
        assert!(
            matches!(fail(&mut db, sql), GlassError::ColumnCountMismatch { .. }),
            "{sql}"
        );
    }
    assert!(matches!(
        fail(
            &mut db,
            "INSERT INTO users (id, id, name) VALUES (1, 2, 'a')"
        ),
        GlassError::InvalidSchema(_)
    ));
    assert!(matches!(
        fail(
            &mut db,
            "INSERT INTO users (id, nope, name) VALUES (1, 2, 'a')"
        ),
        GlassError::ColumnNotFound { .. }
    ));
    assert!(matches!(
        fail(&mut db, "SELECT * FROM nothing"),
        GlassError::TableNotFound(_)
    ));
    for sql in [
        "SELECT * FROM users WHERE name = 'a'",
        "SELECT * FROM users WHERE id != 1",
        "DELETE FROM users WHERE name = 'a'",
    ] {
        assert!(
            matches!(fail(&mut db, sql), GlassError::Unsupported(_)),
            "{sql}"
        );
    }
    let huge = "x".repeat(5000);
    assert!(matches!(
        fail(
            &mut db,
            &format!("INSERT INTO users VALUES (1, '{huge}', TRUE)")
        ),
        GlassError::EntryTooLarge { .. }
    ));
    assert_eq!(db.wal().len(), logged);
}

#[test]
fn duplicate_keys_are_rejected_and_change_nothing() {
    let mut db = with_rows([1, 2, 3]);
    let before = db.execute("SELECT * FROM users").unwrap().rows;
    assert!(matches!(
        fail(&mut db, "INSERT INTO users VALUES (2, 'other', FALSE)"),
        GlassError::DuplicateKey(2)
    ));
    assert!(!db.in_transaction());
    assert_eq!(db.execute("SELECT * FROM users").unwrap().rows, before);

    // Inside a transaction the statement fails and the transaction goes on.
    run(&mut db, "BEGIN");
    insert(&mut db, 4);
    fail(&mut db, "INSERT INTO users VALUES (4, 'again', FALSE)");
    assert!(db.in_transaction());
    run(&mut db, "COMMIT");
    assert_eq!(all(&mut db), [1, 2, 3, 4]);
    let row = db.execute("SELECT * FROM users WHERE id = 4").unwrap().rows;
    assert_eq!(row[0][1], text("u4"));
}

#[test]
fn inserts_with_column_lists_negative_keys_quotes_and_booleans() {
    let mut db = empty();
    run(
        &mut db,
        "create table Notes (body text, ID int primary key, done bool, n int);",
    );
    let result = db
        .execute(
            "insert into notes values ('it''s -- not a comment', -5, false, -9223372036854775808)",
        )
        .unwrap();
    assert_eq!(result.rows_affected, 1);
    run(
        &mut db,
        "INSERT INTO NOTES (n, done, id, body) VALUES (7, TRUE, -6, 'ação 🚀'); -- reordered",
    );
    let result = db.execute("SELECT * FROM notes").unwrap();
    assert_eq!(result.columns, ["body", "ID", "done", "n"]);
    assert_eq!(
        result.rows,
        [
            vec![
                text("ação 🚀"),
                SqlValue::Int(-6),
                SqlValue::Bool(true),
                SqlValue::Int(7)
            ],
            vec![
                text("it's -- not a comment"),
                SqlValue::Int(-5),
                SqlValue::Bool(false),
                SqlValue::Int(i64::MIN)
            ],
        ]
    );
    assert_eq!(result.message, "2 row(s) selected");
}

#[test]
fn selects_by_key_and_range() {
    let mut db = with_rows((1..=20).map(|k| k * 10));
    let keys = |from: i64, to: i64| (from..=to).step_by(10).collect::<Vec<_>>();
    let mut check = |condition: &str, expected: Vec<i64>| {
        let sql = format!("SELECT * FROM users WHERE {condition}");
        assert_eq!(ids(&mut db, &sql), expected, "{condition}");
    };
    check("id = 50", vec![50]);
    check("id = 55", vec![]);
    check("id >= 50 AND id <= 80", keys(50, 80));
    check("id > 50 AND id < 80", keys(60, 70));
    check("id < 40", keys(10, 30));
    check("id <= 40", keys(10, 40));
    check("id > 180", keys(190, 200));
    check("id >= 180", keys(180, 200));
    check("id >= 90 AND id <= 90", vec![90]);
    check("id >= 80 AND id <= 20", vec![]);
    check("id > 41 AND id < 49", vec![]);
    check("id > 10 AND id > 170 AND id <= 190", keys(180, 190));
    check("id = 30 AND id > 30", vec![]);
    check("id > 9223372036854775807", vec![]);
    check("id < -9223372036854775808", vec![]);
    check("id >= -9223372036854775808 AND id < 30", keys(10, 20));
}

#[test]
fn deletes_one_row_or_none() {
    let mut db = with_rows(1..=12);
    let removed = db.execute("DELETE FROM users WHERE id = 6").unwrap();
    assert_eq!(removed.rows_affected, 1);
    let missing = db.execute("DELETE FROM users WHERE id = 6").unwrap();
    assert_eq!(missing.rows_affected, 0);
    for id in [1, 2, 3, 4, 5, 7] {
        run(&mut db, &format!("DELETE FROM users WHERE id = {id}"));
    }
    assert_eq!(all(&mut db), [8, 9, 10, 11, 12]);
    db.assert_tree_invariants().unwrap();
}

#[test]
fn transactions_are_visible_inside_and_discarded_by_rollback() {
    let mut db = with_rows([1, 2]);
    run(&mut db, "BEGIN");
    assert!(matches!(
        fail(&mut db, "BEGIN"),
        GlassError::ActiveTransaction
    ));
    for id in 3..=10 {
        insert(&mut db, id);
    }
    run(&mut db, "DELETE FROM users WHERE id = 1");
    assert_eq!(all(&mut db), (2..=10).collect::<Vec<_>>());
    assert!(matches!(
        fail(&mut db, "CHECKPOINT"),
        GlassError::ActiveTransaction
    ));
    run(&mut db, "ROLLBACK");
    assert_eq!(all(&mut db), [1, 2]);

    run(&mut db, "BEGIN");
    insert(&mut db, 3);
    run(&mut db, "COMMIT");
    assert_eq!(all(&mut db), [1, 2, 3]);
    for sql in ["COMMIT", "ROLLBACK"] {
        assert!(matches!(
            fail(&mut db, sql),
            GlassError::NoActiveTransaction
        ));
    }
}

#[test]
fn checkpoint_empties_the_log() {
    let mut db = with_rows(1..=8);
    assert!(!db.wal().is_empty());
    run(&mut db, "CHECKPOINT;");
    assert_eq!(db.wal().len(), 0);
    db.simulate_crash().unwrap();
    db.recover().unwrap();
    assert_eq!(all(&mut db), (1..=8).collect::<Vec<_>>());
}

#[test]
fn explain_describes_the_plan_and_changes_nothing() {
    let mut db = with_rows(1..=20);
    let metrics = db.pool().metrics();
    let logged = db.wal().len();
    let plans = [
        ("SELECT * FROM users", "FullLeafScan", false),
        ("SELECT * FROM users WHERE id = 3", "PointLookup", true),
        ("SELECT * FROM users WHERE id > 3", "RangeScan", true),
        (
            "SELECT * FROM users WHERE id > 3 AND id < 4",
            "EmptyRange",
            false,
        ),
        (
            "INSERT INTO users VALUES (99, 'x', TRUE)",
            "InsertBTree",
            true,
        ),
        ("DELETE FROM users WHERE id = 3", "DeleteBTree", true),
        ("CHECKPOINT", "Checkpoint", false),
        ("BEGIN", "TransactionControl", false),
    ];
    for (sql, operator, uses_index) in plans {
        let result = db.execute(&format!("EXPLAIN {sql}")).unwrap();
        assert_eq!(result.rows[0][0], text(operator), "{sql}");
        assert_eq!(result.rows[0][1], SqlValue::Bool(uses_index), "{sql}");
        assert!(result.message.starts_with(operator), "{}", result.message);
        assert_eq!(result.events.len(), 1, "only QueryParsed: {sql}");
    }
    assert!(!db.in_transaction());
    assert_eq!(db.wal().len(), logged);
    assert_eq!(db.pool().metrics(), metrics);
    assert_eq!(all(&mut db), (1..=20).collect::<Vec<_>>());
}

#[test]
fn syntax_errors_report_position_and_token() {
    let mut db = empty();
    let cases = [
        // sql, byte, line, column, token
        ("SELEC * FROM t", 0, 1, 1, "'SELEC'"),
        ("SELECT name FROM t", 7, 1, 8, "'name'"),
        ("SELECT * FROM", 13, 1, 14, "end of statement"),
        ("SELECT * FROM t;;", 16, 1, 17, "';'"),
        ("SELECT * FROM t\nWHERE id ~ 1", 25, 2, 10, "'~'"),
        ("SELECT * FROM t WHERE id 1", 25, 1, 26, "'1'"),
        ("INSERT INTO t VALUES ('abc", 22, 1, 23, "''abc'"),
        (
            "INSERT INTO t VALUES (9223372036854775808)",
            22,
            1,
            23,
            "'9223372036854775808'",
        ),
        ("INSERT INTO t VALUES (12ab)", 22, 1, 23, "'12ab'"),
        ("INSERT INTO t VALUES ()", 22, 1, 23, "')'"),
        ("CREATE TABLE t (id FLOAT)", 19, 1, 20, "'FLOAT'"),
        ("CREATE TABLE select (id INT)", 13, 1, 14, "'select'"),
        ("DELETE FROM t", 13, 1, 14, "end of statement"),
        ("DELETE FROM t WHERE id > 1", 23, 1, 24, "'>'"),
        ("é ! 1", 3, 1, 3, "'!'"),
        ("-- only a comment", 17, 1, 18, "end of statement"),
        ("EXPLAIN EXPLAIN BEGIN", 8, 1, 9, "'EXPLAIN'"),
    ];
    for (sql, pos, line, col, token) in cases {
        match fail(&mut db, sql) {
            GlassError::SyntaxError {
                position,
                token: found,
                message,
            } => {
                assert_eq!(
                    (position.pos, position.line, position.col, found.as_str()),
                    (pos, line, col, token),
                    "{sql}: {message}"
                );
            }
            other => panic!("{sql}: {other}"),
        }
        assert!(db.last_events().is_empty());
    }
    let shown = fail(&mut db, "SELECT + FROM t").to_string();
    assert!(
        shown.contains("column 8") && shown.contains("'+'"),
        "{shown}"
    );
}

#[test]
fn a_crashed_database_refuses_statements_until_recovered() {
    let mut db = with_rows([1]);
    assert!(matches!(db.recover(), Err(GlassError::NotCrashed)));
    db.simulate_crash().unwrap();
    assert!(db.is_crashed());
    for sql in ["SELECT * FROM users", "not even sql", "BEGIN"] {
        assert!(matches!(fail(&mut db, sql), GlassError::DatabaseCrashed));
    }
    assert!(matches!(
        db.insert(9, vec![]),
        Err(GlassError::DatabaseCrashed)
    ));
    assert!(matches!(
        db.simulate_crash(),
        Err(GlassError::DatabaseCrashed)
    ));
    db.recover().unwrap();
    assert!(!db.is_crashed());
    assert_eq!(all(&mut db), [1]);
}

#[test]
fn recovery_in_place_handles_injected_faults() {
    for (point, committed) in [
        (FaultPoint::BeforeCommitSync, false),
        (FaultPoint::AfterCommitSyncBeforeDbFlush, true),
        (FaultPoint::CorruptWalTail, false),
    ] {
        let mut db = with_rows(1..=3);
        db.fault_injector_mut().arm(point);
        assert!(matches!(
            fail(&mut db, "INSERT INTO users VALUES (4, 'd', TRUE)"),
            GlassError::SimulatedCrash(_)
        ));
        let (report, _) = db.recover().unwrap();
        assert_eq!(
            report.corrupt_tail_detected,
            point == FaultPoint::CorruptWalTail
        );
        let expected = if committed { 4 } else { 3 };
        assert_eq!(
            all(&mut db),
            (1..=expected).collect::<Vec<_>>(),
            "{point:?}"
        );
        db.assert_tree_invariants().unwrap();
        insert(&mut db, 100);
    }
}

#[test]
fn repeated_crashes_and_recoveries_keep_every_committed_row() {
    let mut db = empty();
    run(&mut db, CREATE);
    for round in 0..6 {
        for k in 0..5 {
            insert(&mut db, round * 10 + k);
        }
        run(
            &mut db,
            &format!("DELETE FROM users WHERE id = {}", round * 10),
        );
        if round % 2 == 0 {
            run(&mut db, "CHECKPOINT");
        }
        run(&mut db, "BEGIN");
        insert(&mut db, 1000 + round);
        db.simulate_crash().unwrap();
        db.recover().unwrap();
        db.assert_tree_invariants().unwrap();
        assert_eq!(all(&mut db).len() as i64, (round + 1) * 4);
    }
}
