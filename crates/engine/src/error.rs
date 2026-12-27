//! Error type shared by every engine module.

use crate::sql::Position;
use crate::storage::PageId;

/// Every failure the engine can report.
#[derive(Debug, thiserror::Error)]
pub enum GlassError {
    /// An underlying I/O operation failed. Stored as text so that the error
    /// type stays platform independent.
    #[error("I/O error: {0}")]
    Io(String),
    /// The page does not exist in the storage.
    #[error("page {page_id} is out of bounds (page count: {page_count})")]
    PageOutOfBounds { page_id: PageId, page_count: u32 },
    /// Page 0 does not start with the GlassDB magic bytes.
    #[error("invalid magic bytes: not a GlassDB database")]
    InvalidMagic,
    /// The database was written with an unknown format version.
    #[error("unsupported format version {0}")]
    UnsupportedVersion(u16),
    /// The database declares a page size other than 4096.
    #[error("invalid page size {0}")]
    InvalidPageSize(u16),
    /// No frame can be evicted because all of them are pinned.
    #[error("buffer pool is full: all frames are pinned")]
    BufferPoolFull,
    /// Unpin requested for a resident page whose pin count is already zero.
    #[error("page {0} is not pinned")]
    PageNotPinned(PageId),
    /// The page is not resident in the buffer pool.
    #[error("page {0} is not in the buffer pool")]
    PageNotInPool(PageId),
    /// The operation requires an unpinned page.
    #[error("page {0} is pinned")]
    PagePinned(PageId),
    /// Page 0 belongs to the database header and is managed only by the pager.
    #[error("page 0 is reserved for the database header")]
    HeaderPageAccess,
    /// The page cannot be released (it is page 0 or already free).
    #[error("cannot free page {page_id}: {reason}")]
    InvalidFree {
        page_id: PageId,
        reason: &'static str,
    },
    /// A configuration value is outside its accepted range.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
    /// A value cannot fit in a leaf even on its own.
    #[error("value of {len} bytes is too large: a page holds at most {max}")]
    EntryTooLarge { len: usize, max: usize },
    /// A node was serialized with more content than a page holds.
    #[error("node of {size} bytes does not fit in a page")]
    NodeOverflow { size: usize },
    /// Persisted data is inconsistent.
    #[error("corrupt database: {0}")]
    CorruptPage(String),
    /// The write-ahead log cannot be written or interpreted.
    #[error("corrupt write-ahead log: {0}")]
    WalCorrupt(String),
    /// The operation is not allowed while a transaction is open.
    #[error("a transaction is already active")]
    ActiveTransaction,
    /// The operation needs an open transaction.
    #[error("no transaction is active")]
    NoActiveTransaction,
    /// A fault armed on the [`FaultInjector`](crate::FaultInjector) fired.
    #[error("simulated crash: {0}")]
    SimulatedCrash(String),
    /// A dirty page was about to reach storage before its WAL frame.
    #[error(
        "WAL rule violation: page {page_id} has LSN {page_lsn}, \
         but the log is synced only up to {synced_lsn}"
    )]
    WalRuleViolation {
        page_id: PageId,
        page_lsn: u64,
        synced_lsn: u64,
    },
    /// An earlier failure left the in-memory state unreliable. Call
    /// [`Database::recover`](crate::Database::recover) or reopen the database.
    #[error("database must be recovered or reopened: {0}")]
    Poisoned(String),
    /// The statement is not valid SQL.
    #[error("syntax error at {position}: {message} (found {token})")]
    SyntaxError {
        message: String,
        position: Position,
        token: String,
    },
    /// The database already has its table.
    #[error("table '{0}' already exists (only one table per database is supported)")]
    TableAlreadyExists(String),
    /// The statement names a table that does not exist.
    #[error("table '{0}' does not exist")]
    TableNotFound(String),
    /// The statement names a column that does not exist.
    #[error("column '{column}' does not exist in table '{table}'")]
    ColumnNotFound { table: String, column: String },
    /// The table definition is not acceptable.
    #[error("invalid schema: {0}")]
    InvalidSchema(String),
    /// The table definition does not fit in page 0.
    #[error("catalog of {size} bytes is too large: page 0 holds at most {max}")]
    CatalogTooLarge { size: usize, max: usize },
    /// The number of values differs from the number of columns.
    #[error("expected {expected} values, found {found}")]
    ColumnCountMismatch { expected: usize, found: usize },
    /// A value has the wrong type for its column.
    #[error("column '{column}' is {expected}, found {found}")]
    TypeMismatch {
        column: String,
        expected: &'static str,
        found: &'static str,
    },
    /// A row with this primary key is already stored.
    #[error("duplicate primary key {0}")]
    DuplicateKey(i64),
    /// The statement is valid SQL that this engine cannot run.
    #[error("unsupported statement: {0}")]
    Unsupported(String),
    /// The database lost its RAM and has not been recovered.
    #[error("database has crashed: call recover() first")]
    DatabaseCrashed,
    /// A snapshot could not be turned into JSON.
    #[error("serialization failed: {0}")]
    Serialization(String),
    /// Recovery was requested for a healthy database.
    #[error("database has not crashed: there is nothing to recover")]
    NotCrashed,
}

impl From<std::io::Error> for GlassError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// Result alias used across the engine.
pub type Result<T> = std::result::Result<T, GlassError>;
