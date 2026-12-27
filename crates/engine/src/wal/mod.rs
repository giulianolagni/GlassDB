//! Write-ahead log: frame format, backends, manager, recovery and the fault
//! injector used to test them.
//!
//! The log is redo-only. [`Database`](crate::Database) never lets uncommitted
//! content reach the database file (NO-STEAL), so recovery only has to
//! reapply the page images of committed transactions.

mod backend;
#[cfg(test)]
mod crash_tests;
mod fault;
mod frame;
mod manager;
mod recovery;

#[cfg(not(target_arch = "wasm32"))]
pub use backend::FileWalBackend;
pub use backend::{MemoryWalBackend, WalBackend};
pub use fault::{FaultInjector, FaultPoint, TailDamage};
pub use frame::{
    FrameError, WalFrame, WalRecordType, FRAME_CRC_SIZE, FRAME_HEADER_SIZE, MAX_PAYLOAD_LEN,
};
pub use manager::{WalEntrySummary, WalManager, WalScan, HISTORY_LIMIT};
pub(crate) use recovery::recover;
pub use recovery::RecoveryReport;
