//! `.bench <n>`: inserts, point lookups and a range scan on the open database.
//!
//! It works on the table `bench (id INT PRIMARY KEY, payload TEXT)`, creating
//! it in a database without a table. Running it again appends `n` more rows
//! after the largest key.

use std::io::Write;
use std::time::{Duration, Instant};

use glassdb_engine::{ColumnType, GlassError, SqlValue, TableSchema};

use crate::error::CliError;
use crate::shell::Db;

const CREATE: &str = "CREATE TABLE bench (id INT PRIMARY KEY, payload TEXT)";
const RANGE_ROWS: u32 = 100;

fn is_bench_table(schema: &TableSchema) -> bool {
    let expected = [
        ("id", ColumnType::Int, true),
        ("payload", ColumnType::Text, false),
    ];
    schema.name.eq_ignore_ascii_case("bench")
        && schema.columns.len() == expected.len()
        && schema.columns.iter().zip(expected).all(|(column, wanted)| {
            column.name.eq_ignore_ascii_case(wanted.0)
                && column.col_type == wanted.1
                && column.is_primary_key == wanted.2
        })
}

/// The table to fill, created if the database has none.
fn prepare(db: &mut Db) -> Result<TableSchema, CliError> {
    if db.is_crashed() {
        return Err(GlassError::DatabaseCrashed.into());
    }
    if db.in_transaction() {
        return Err(CliError::Usage(
            ".bench runs its own transaction: COMMIT or ROLLBACK first".to_owned(),
        ));
    }
    if db.schema().is_none() {
        db.execute(CREATE)?;
    }
    db.schema()
        .filter(|schema| is_bench_table(schema))
        .cloned()
        .ok_or_else(|| {
            CliError::Usage(
                ".bench needs a new database or one holding only the table \
                 'bench (id INT PRIMARY KEY, payload TEXT)'"
                    .to_owned(),
            )
        })
}

/// Inserts `count` rows from key `first` in the open transaction.
fn insert(db: &mut Db, schema: &TableSchema, first: i64, count: u32) -> Result<(), CliError> {
    for key in (first..).take(count as usize) {
        let row = [SqlValue::Int(key), SqlValue::Text(format!("row-{key}"))];
        let (key, value) = schema.encode_row(&row)?;
        db.insert(key, value)?;
    }
    Ok(())
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// A step that visits every offset below `count` once, far from in order.
fn stride(count: u64) -> u64 {
    let mut step = count * 5 / 8 + 1;
    while gcd(step, count) != 1 {
        step += 1;
    }
    step
}

fn millis(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}

fn per_second(operations: u32, time: Duration) -> f64 {
    f64::from(operations) / time.as_secs_f64().max(1e-9)
}

pub fn run(db: &mut Db, count: u32, out: &mut impl Write) -> Result<(), CliError> {
    let schema = prepare(db)?;
    let first = match db.scan_all()?.last() {
        Some(&(key, _)) => key.checked_add(1),
        None => Some(1),
    }
    .filter(|first| first.checked_add(i64::from(count)).is_some())
    .ok_or_else(|| CliError::Usage("the keys of 'bench' are exhausted".to_owned()))?;
    writeln!(out, "bench: {count} rows, keys from {first}")?;
    out.flush()?;

    let start = Instant::now();
    db.begin()?;
    if let Err(error) = insert(db, &schema, first, count) {
        // The insert error is the one worth reporting.
        let _ = db.rollback();
        return Err(error);
    }
    db.commit()?;
    let inserted = start.elapsed();
    let start = Instant::now();
    db.checkpoint()?;
    let checkpointed = start.elapsed();

    let before = db.pool().metrics();
    let total = u64::from(count);
    let step = stride(total);
    let start = Instant::now();
    let mut offset = 0;
    for _ in 0..count {
        offset = (offset + step) % total;
        // `offset < count`, and `first + count` was checked above.
        let key = first + offset as i64;
        if db.get(key)?.is_none() {
            return Err(GlassError::CorruptPage(format!("bench: key {key} is missing")).into());
        }
    }
    let looked_up = start.elapsed();

    let span = count.min(RANGE_ROWS);
    let low = first + i64::from((count - span) / 2);
    let start = Instant::now();
    let scanned = db.range_scan(low, low + i64::from(span) - 1)?.len();
    let scan = start.elapsed();
    let after = db.pool().metrics();

    let state = db.inspect_state()?;
    writeln!(
        out,
        "insert + commit : {:>10.2} ms  {:>12.0} rows/s",
        millis(inserted),
        per_second(count, inserted)
    )?;
    writeln!(out, "checkpoint      : {:>10.2} ms", millis(checkpointed))?;
    writeln!(
        out,
        "durable insert  : {:>10.2} ms  {:>12.0} rows/s",
        millis(inserted + checkpointed),
        per_second(count, inserted + checkpointed)
    )?;
    writeln!(
        out,
        "point lookups   : {:>10.2} ms  {:>12.0} ops/s ({count} lookups)",
        millis(looked_up),
        per_second(count, looked_up)
    )?;
    writeln!(
        out,
        "range scan      : {:>10.3} ms  {:>12.0} rows/s ({scanned} rows)",
        millis(scan),
        per_second(span, scan)
    )?;
    writeln!(
        out,
        "tree depth {}, page_count {}",
        state.tree.depth, state.header.page_count
    )?;
    writeln!(
        out,
        "buffer pool during reads: {} hits, {} misses ({} frames)",
        after.hits - before.hits,
        after.misses - before.misses,
        state.buffer_pool.capacity
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stride_visits_every_offset() {
        for count in [1, 2, 8, 100, 2000] {
            let step = stride(count);
            let mut seen: Vec<u64> = (0..count).map(|i| i * step % count).collect();
            seen.sort_unstable();
            seen.dedup();
            assert_eq!(seen.len() as u64, count);
        }
    }
}
