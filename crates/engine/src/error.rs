//! Error type shared by every engine module.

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
    /// An earlier failure left the in-memory state unreliable. Reopen the
    /// database to run recovery.
    #[error("database must be reopened: {0}")]
    Poisoned(String),
}

impl From<std::io::Error> for GlassError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// Result alias used across the engine.
pub type Result<T> = std::result::Result<T, GlassError>;
