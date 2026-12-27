//! Runs parsed statements against a [`Database`].
//!
//! Statements are fully checked against the schema before a transaction is
//! started, so a rejected one writes nothing to the log. The exception is a
//! duplicate key, found by the insert itself.

use serde::{Deserialize, Serialize};

use super::ast::{CompareOp, Condition, Statement};
use super::parser::parse;
use crate::btree::BTree;
use crate::catalog::{SqlValue, TableSchema};
use crate::db::Database;
use crate::error::{GlassError, Result};
use crate::storage::StorageBackend;
use crate::trace::TraceEvent;
use crate::wal::WalBackend;

/// Outcome of one statement.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryResult {
    /// Names of the columns of `rows`.
    pub columns: Vec<String>,
    /// Result rows.
    pub rows: Vec<Vec<SqlValue>>,
    /// Human readable summary.
    pub message: String,
    /// Rows inserted or deleted.
    pub rows_affected: usize,
    /// What the engine did.
    pub events: Vec<TraceEvent>,
}

impl QueryResult {
    fn message(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            ..Self::default()
        }
    }

    fn affected(rows_affected: usize, message: &str) -> Self {
        Self {
            rows_affected,
            ..Self::message(format!("{rows_affected} row(s) {message}"))
        }
    }
}

/// How a `SELECT` reaches its rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccessPath {
    FullLeafScan,
    PointLookup(i64),
    /// Inclusive bounds, `low < high`.
    RangeScan(i64, i64),
    /// The conditions cannot all hold.
    EmptyRange,
}

/// Intersects the conditions, all on the primary key, into one key range.
fn plan_select(schema: &TableSchema, conditions: &[Condition]) -> Result<AccessPath> {
    if conditions.is_empty() {
        return Ok(AccessPath::FullLeafScan);
    }
    // `None` once nothing can match.
    let mut range = Some((i64::MIN, i64::MAX));
    for condition in conditions {
        let key = key_operand(schema, &condition.column, &condition.value)?;
        let (low, high) = match condition.op {
            CompareOp::Eq => (Some(key), Some(key)),
            CompareOp::Ge => (Some(key), Some(i64::MAX)),
            CompareOp::Gt => (key.checked_add(1), Some(i64::MAX)),
            CompareOp::Le => (Some(i64::MIN), Some(key)),
            CompareOp::Lt => (Some(i64::MIN), key.checked_sub(1)),
            CompareOp::NotEq => {
                return Err(GlassError::Unsupported(format!(
                    "'{}' in WHERE: use =, <, <=, > or >= on the primary key",
                    condition.op.symbol()
                )))
            }
        };
        range = match (range, low, high) {
            (Some((a, b)), Some(low), Some(high)) => Some((a.max(low), b.min(high))),
            _ => None,
        };
    }
    Ok(match range {
        Some((low, high)) if low == high => AccessPath::PointLookup(low),
        Some((low, high)) if low < high => AccessPath::RangeScan(low, high),
        _ => AccessPath::EmptyRange,
    })
}

/// The integer compared with the primary key in `column op value`.
fn key_operand(schema: &TableSchema, column: &str, value: &SqlValue) -> Result<i64> {
    let index = schema.column_index(column)?;
    let definition = &schema.columns[index];
    if !definition.is_primary_key {
        return Err(GlassError::Unsupported(format!(
            "WHERE on '{}': only the primary key can be filtered",
            definition.name
        )));
    }
    match value {
        SqlValue::Int(key) => Ok(*key),
        other => Err(GlassError::TypeMismatch {
            column: definition.name.clone(),
            expected: definition.col_type.sql_name(),
            found: other.column_type().sql_name(),
        }),
    }
}

/// Puts the values of an `INSERT` in schema order. There is no `NULL`, so a
/// column list must name every column exactly once.
fn arrange_row(
    schema: &TableSchema,
    columns: Option<&[String]>,
    values: &[SqlValue],
) -> Result<Vec<SqlValue>> {
    let count_mismatch = |expected| GlassError::ColumnCountMismatch {
        expected,
        found: values.len(),
    };
    let Some(columns) = columns else {
        return Ok(values.to_vec());
    };
    if columns.len() != values.len() {
        return Err(count_mismatch(columns.len()));
    }
    let mut row: Vec<Option<SqlValue>> = vec![None; schema.columns.len()];
    for (name, value) in columns.iter().zip(values) {
        let slot = &mut row[schema.column_index(name)?];
        if slot.replace(value.clone()).is_some() {
            return Err(GlassError::InvalidSchema(format!(
                "column '{name}' appears twice in the column list"
            )));
        }
    }
    row.into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| count_mismatch(schema.columns.len()))
}

/// The schema of the table called `name`.
fn table<S: StorageBackend, W: WalBackend>(db: &Database<S, W>, name: &str) -> Result<TableSchema> {
    db.schema()
        .filter(|schema| schema.name.eq_ignore_ascii_case(name))
        .cloned()
        .ok_or_else(|| GlassError::TableNotFound(name.to_owned()))
}

/// Validates an `INSERT` and returns its key and leaf value.
fn prepare_insert(
    schema: &TableSchema,
    columns: Option<&[String]>,
    values: &[SqlValue],
) -> Result<(i64, Vec<u8>)> {
    schema.encode_row(&arrange_row(schema, columns, values)?)
}

fn select<S: StorageBackend, W: WalBackend>(
    db: &mut Database<S, W>,
    name: &str,
    conditions: &[Condition],
) -> Result<QueryResult> {
    let schema = table(db, name)?;
    let entries = match plan_select(&schema, conditions)? {
        AccessPath::FullLeafScan => db.scan_all()?,
        AccessPath::PointLookup(key) => db.get(key)?.map(|v| (key, v)).into_iter().collect(),
        AccessPath::RangeScan(low, high) => db.range_scan(low, high)?,
        AccessPath::EmptyRange => Vec::new(),
    };
    let rows = entries
        .iter()
        .map(|(key, value)| schema.decode_row(*key, value))
        .collect::<Result<Vec<_>>>()?;
    Ok(QueryResult {
        columns: schema.columns.into_iter().map(|c| c.name).collect(),
        message: format!("{} row(s) selected", rows.len()),
        rows,
        ..QueryResult::default()
    })
}

/// One line of an `EXPLAIN`.
struct Plan {
    operator: &'static str,
    uses_index: bool,
    detail: String,
    cost: String,
}

impl Plan {
    fn new(operator: &'static str, uses_index: bool, detail: String, cost: String) -> Self {
        Self {
            operator,
            uses_index,
            detail,
            cost,
        }
    }

    fn into_result(self) -> QueryResult {
        let text = |value: &str| SqlValue::Text(value.to_owned());
        QueryResult {
            columns: ["operator", "uses_index", "detail", "estimated_cost"]
                .map(str::to_owned)
                .to_vec(),
            rows: vec![vec![
                text(self.operator),
                SqlValue::Bool(self.uses_index),
                text(&self.detail),
                text(&self.cost),
            ]],
            message: format!(
                "{}: {} | B+Tree index: {} | cost: {}",
                self.operator,
                self.detail,
                if self.uses_index { "yes" } else { "no" },
                self.cost
            ),
            ..QueryResult::default()
        }
    }
}

/// Describes how `statement` would run, changing nothing: no transaction, no
/// log record and no buffer pool access.
fn explain<S: StorageBackend, W: WalBackend>(
    db: &mut Database<S, W>,
    statement: &Statement,
) -> Result<QueryResult> {
    let plan = match statement {
        Statement::Select {
            table: name,
            conditions,
        } => {
            let schema = table(db, name)?;
            let path = plan_select(&schema, conditions)?;
            let depth = db.tree_depth()?;
            let key = &schema.columns[schema.primary_key_index()?].name;
            let target = &schema.name;
            match path {
                AccessPath::FullLeafScan => Plan::new(
                    "FullLeafScan",
                    false,
                    format!("read every leaf of {target} along the leaf chain"),
                    format!("O(n): {depth} page(s) down, then every other leaf"),
                ),
                AccessPath::PointLookup(value) => Plan::new(
                    "PointLookup",
                    true,
                    format!("search {target} for {key} = {value}"),
                    format!("O(log n): {depth} page(s)"),
                ),
                AccessPath::RangeScan(low, high) => Plan::new(
                    "RangeScan",
                    true,
                    format!("scan {target} for {low} <= {key} <= {high}"),
                    format!("O(log n + k): {depth} page(s) down, then the leaves in range"),
                ),
                AccessPath::EmptyRange => Plan::new(
                    "EmptyRange",
                    false,
                    format!("no {key} can satisfy every condition"),
                    "O(1): no page is read".to_owned(),
                ),
            }
        }
        Statement::Insert {
            table: name,
            columns,
            values,
        } => {
            let schema = table(db, name)?;
            let (key, value) = prepare_insert(&schema, columns.as_deref(), values)?;
            let depth = db.tree_depth()?;
            Plan::new(
                "InsertBTree",
                true,
                format!(
                    "insert key {key} ({} value bytes) into {}",
                    value.len(),
                    schema.name
                ),
                format!("O(log n): {depth} page(s), plus splits of full nodes"),
            )
        }
        Statement::Delete {
            table: name,
            column,
            value,
        } => {
            let schema = table(db, name)?;
            let key = key_operand(&schema, column, value)?;
            let depth = db.tree_depth()?;
            Plan::new(
                "DeleteBTree",
                true,
                format!("delete key {key} from {}", schema.name),
                format!("O(log n): {depth} page(s), plus borrows or merges"),
            )
        }
        Statement::CreateTable(schema) => {
            if let Some(existing) = db.schema() {
                return Err(GlassError::TableAlreadyExists(existing.name.clone()));
            }
            schema.validate()?;
            Plan::new(
                "CreateTable",
                false,
                format!("write the catalog of {} to page 0", schema.name),
                "O(1): one logged page".to_owned(),
            )
        }
        Statement::Checkpoint => Plan::new(
            "Checkpoint",
            false,
            "write every dirty page, sync and empty the log".to_owned(),
            "O(dirty pages)".to_owned(),
        ),
        Statement::Begin | Statement::Commit | Statement::Rollback => Plan::new(
            "TransactionControl",
            false,
            statement.command().to_owned(),
            "O(pages changed by the transaction)".to_owned(),
        ),
        Statement::Explain(_) => return Err(GlassError::Unsupported("nested EXPLAIN".to_owned())),
    };
    Ok(plan.into_result())
}

fn run<S: StorageBackend, W: WalBackend>(
    db: &mut Database<S, W>,
    statement: &Statement,
) -> Result<QueryResult> {
    match statement {
        Statement::CreateTable(schema) => {
            db.define_table(schema.clone())?;
            Ok(QueryResult::message(format!(
                "table '{}' created",
                schema.name
            )))
        }
        Statement::Insert {
            table: name,
            columns,
            values,
        } => {
            let schema = table(db, name)?;
            let (key, value) = prepare_insert(&schema, columns.as_deref(), values)?;
            // The failed operation is discarded, replacement included.
            db.write(|pool| match BTree::insert(pool, key, value)? {
                None => Ok(()),
                Some(_) => Err(GlassError::DuplicateKey(key)),
            })?;
            Ok(QueryResult::affected(1, "inserted"))
        }
        Statement::Select {
            table: name,
            conditions,
        } => select(db, name, conditions),
        Statement::Delete {
            table: name,
            column,
            value,
        } => {
            let schema = table(db, name)?;
            let key = key_operand(&schema, column, value)?;
            let removed = db.delete(key)?.is_some();
            Ok(QueryResult::affected(usize::from(removed), "deleted"))
        }
        Statement::Begin => {
            let id = db.begin()?;
            Ok(QueryResult::message(format!("transaction {id} started")))
        }
        Statement::Commit => {
            db.commit()?;
            Ok(QueryResult::message("transaction committed"))
        }
        Statement::Rollback => {
            db.rollback()?;
            Ok(QueryResult::message("transaction rolled back"))
        }
        Statement::Checkpoint => {
            db.checkpoint()?;
            Ok(QueryResult::message("checkpoint complete"))
        }
        Statement::Explain(inner) => explain(db, inner),
    }
}

/// Parses and runs one statement. Events are left in the database collector.
pub(crate) fn execute<S: StorageBackend, W: WalBackend>(
    db: &mut Database<S, W>,
    sql: &str,
) -> Result<QueryResult> {
    db.ensure_usable()?;
    let statement = parse(sql)?;
    db.record(|| TraceEvent::QueryParsed {
        sql: sql.to_owned(),
        command: statement.command().to_owned(),
    });
    run(db, &statement)
}
