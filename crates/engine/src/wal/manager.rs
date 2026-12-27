//! LSN and transaction id allocation on top of a [`WalBackend`].

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use super::backend::WalBackend;
use super::frame::{self, FrameError, RawHeader, WalFrame, WalRecordType, FRAME_CRC_SIZE};
use super::TailDamage;
use crate::error::{GlassError, Result};
use crate::storage::PageId;
use crate::trace::{TraceCollector, TraceEvent};

/// Number of frame summaries kept for inspection.
pub const HISTORY_LIMIT: usize = 256;

/// Metadata of one frame, kept in memory for inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalEntrySummary {
    /// Log sequence number.
    pub lsn: u64,
    /// Owning transaction.
    pub tx_id: u64,
    /// Kind of record.
    pub record_type: WalRecordType,
    /// Page of a `PageWrite`, otherwise `0`.
    pub page_id: PageId,
    /// Payload bytes.
    pub payload_len: u32,
    /// Checksum stored in the frame.
    pub crc32: u32,
    /// `false` for a damaged tail found by recovery.
    pub crc_valid: bool,
    /// Whether the frame is durable.
    pub synced: bool,
    /// Whether a checkpoint already removed it from the log.
    pub checkpointed: bool,
}

#[derive(Debug, Clone, Copy)]
struct Tracked {
    offset: u64,
    summary: WalEntrySummary,
}

/// Every valid frame of the log, and what stopped the scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalScan {
    /// Valid frames in log order.
    pub frames: Vec<WalFrame>,
    /// Offset of the first byte that is not part of a valid frame.
    pub valid_len: u64,
    /// Length of the log.
    pub total_len: u64,
    /// Why the tail is invalid, `None` if the whole log is valid.
    pub tail_error: Option<FrameError>,
}

impl WalScan {
    /// Whether the log has a truncated or damaged tail.
    pub fn has_corrupt_tail(&self) -> bool {
        self.tail_error.is_some()
    }
}

/// Owns the log backend and numbers what goes into it.
#[derive(Debug)]
pub struct WalManager<W: WalBackend> {
    backend: W,
    next_lsn: u64,
    last_appended_lsn: u64,
    last_synced_lsn: u64,
    next_tx_id: u64,
    history: VecDeque<Tracked>,
    /// A failed append could not be undone: anything written after it would be
    /// unreachable by recovery.
    broken: bool,
    trace: TraceCollector,
}

impl<W: WalBackend> WalManager<W> {
    /// Manages `backend`, numbering from `1`. Recovery moves the counters past
    /// whatever the log already holds.
    pub fn new(backend: W) -> Self {
        Self {
            backend,
            next_lsn: 1,
            last_appended_lsn: 0,
            last_synced_lsn: 0,
            next_tx_id: 1,
            history: VecDeque::new(),
            broken: false,
            trace: TraceCollector::new(),
        }
    }

    /// Appends one record (without syncing) and returns its LSN. A `Begin`
    /// consumes its transaction id.
    pub fn append_frame(
        &mut self,
        tx_id: u64,
        record_type: WalRecordType,
        page_id: PageId,
        payload: &[u8],
    ) -> Result<u64> {
        if self.broken {
            return Err(GlassError::WalCorrupt(
                "an earlier append left a partial frame".to_owned(),
            ));
        }
        let lsn = self.next_lsn;
        let bytes = frame::encode_parts(lsn, tx_id, record_type, page_id, payload)?;
        let offset = self.backend.len();
        if let Err(error) = self.backend.append(&bytes) {
            self.broken = self.backend.truncate(offset).is_err();
            return Err(error);
        }
        self.next_lsn = lsn.saturating_add(1);
        self.last_appended_lsn = lsn;
        self.trace.record_with(|| TraceEvent::WalAppend {
            lsn,
            tx_id,
            record_type: record_type.name().to_owned(),
            page_id,
            payload_len: payload.len(),
        });
        if record_type == WalRecordType::Begin {
            self.next_tx_id = self.next_tx_id.max(tx_id.saturating_add(1));
        }
        let mut crc = [0; FRAME_CRC_SIZE];
        crc.copy_from_slice(&bytes[bytes.len() - FRAME_CRC_SIZE..]);
        self.remember(
            offset,
            WalEntrySummary {
                lsn,
                tx_id,
                record_type,
                page_id,
                payload_len: payload.len() as u32,
                crc32: u32::from_le_bytes(crc),
                crc_valid: true,
                synced: false,
                checkpointed: false,
            },
        );
        Ok(lsn)
    }

    fn remember(&mut self, offset: u64, summary: WalEntrySummary) {
        if self.history.len() == HISTORY_LIMIT {
            self.history.pop_front();
        }
        self.history.push_back(Tracked { offset, summary });
    }

    /// Makes every appended frame durable.
    pub fn sync(&mut self) -> Result<()> {
        self.backend.sync()?;
        self.last_synced_lsn = self.last_appended_lsn;
        let up_to_lsn = self.last_synced_lsn;
        self.trace.record_with(|| TraceEvent::WalSync { up_to_lsn });
        for entry in &mut self.history {
            entry.summary.synced |= entry.summary.crc_valid && !entry.summary.checkpointed;
        }
        Ok(())
    }

    /// Reports appends and syncs to `trace`.
    pub(crate) fn set_trace(&mut self, trace: TraceCollector) {
        self.trace = trace;
    }

    /// Where recovery reports to.
    pub(super) fn trace(&self) -> &TraceCollector {
        &self.trace
    }

    /// Forgets what recovery is about to read again from the log.
    pub(crate) fn prepare_recovery(&mut self) {
        self.history.retain(|e| e.summary.checkpointed);
        self.broken = false;
    }

    /// Discards everything from byte `len` on.
    pub fn truncate(&mut self, len: u64) -> Result<()> {
        self.backend.truncate(len)?;
        self.history
            .retain(|e| e.summary.checkpointed || e.offset < len);
        Ok(())
    }

    /// Empties the log after a checkpoint, keeping the history.
    pub(crate) fn truncate_after_checkpoint(&mut self) -> Result<()> {
        self.backend.truncate(0)?;
        for entry in &mut self.history {
            entry.summary.checkpointed = true;
        }
        Ok(())
    }

    /// Reads the log up to the first invalid frame.
    pub fn read_frames(&mut self) -> Result<WalScan> {
        let bytes = self.backend.read_all()?;
        let mut frames = Vec::new();
        let mut offset = 0;
        let mut tail_error = None;
        while offset < bytes.len() {
            match WalFrame::decode(&bytes[offset..]) {
                Ok((frame, consumed)) => {
                    frames.push(frame);
                    offset += consumed;
                }
                Err(error) => {
                    tail_error = Some(error);
                    break;
                }
            }
        }
        Ok(WalScan {
            frames,
            valid_len: offset as u64,
            total_len: bytes.len() as u64,
            tail_error,
        })
    }

    /// Bytes of the log from `offset` on.
    pub(super) fn read_from(&mut self, offset: u64) -> Result<Vec<u8>> {
        let mut bytes = self.backend.read_all()?;
        let at = usize::try_from(offset).map_or(bytes.len(), |at| at.min(bytes.len()));
        Ok(bytes.split_off(at))
    }

    /// Adopts what recovery found: the counters move forward, never back, and
    /// the valid frames (already synced) enter the history.
    pub(super) fn resume(&mut self, frames: &[WalFrame], last_lsn: u64, next_tx_id: u64) {
        self.next_lsn = self.next_lsn.max(last_lsn.saturating_add(1));
        self.last_appended_lsn = last_lsn;
        self.last_synced_lsn = last_lsn;
        self.next_tx_id = self.next_tx_id.max(next_tx_id);
        let skipped = frames.len().saturating_sub(HISTORY_LIMIT);
        let mut offset = 0;
        for (index, frame) in frames.iter().enumerate() {
            let len = frame::FRAME_HEADER_SIZE + frame.payload.len() + FRAME_CRC_SIZE;
            if index >= skipped {
                self.remember(
                    offset,
                    WalEntrySummary {
                        lsn: frame.lsn,
                        tx_id: frame.tx_id,
                        record_type: frame.record_type,
                        page_id: frame.page_id,
                        payload_len: frame.payload.len() as u32,
                        crc32: frame.checksum(),
                        crc_valid: true,
                        synced: true,
                        checkpointed: false,
                    },
                );
            }
            offset += len as u64;
        }
    }

    /// Keeps a trace of a damaged tail that recovery removed, if its header is
    /// still readable.
    pub(super) fn remember_damaged(&mut self, offset: u64, tail: &[u8]) {
        let Some(header) = RawHeader::read(tail) else {
            return;
        };
        let Some(record_type) = WalRecordType::from_u8(header.record_type) else {
            return;
        };
        // The checksum of this frame, not of whatever follows it: `0` if the
        // frame is cut short.
        let crc32 = usize::try_from(header.payload_len)
            .ok()
            .and_then(|len| len.checked_add(frame::FRAME_HEADER_SIZE))
            .and_then(|at| tail.get(at..))
            .and_then(|rest| rest.first_chunk::<FRAME_CRC_SIZE>())
            .map_or(0, |crc| u32::from_le_bytes(*crc));
        self.remember(
            offset,
            WalEntrySummary {
                lsn: header.lsn,
                tx_id: header.tx_id,
                record_type,
                page_id: header.page_id,
                payload_len: header.payload_len,
                crc32,
                crc_valid: false,
                synced: false,
                checkpointed: false,
            },
        );
    }

    /// Damages the frame that starts at `offset` and runs to the end of the
    /// log, as a torn or bit-rotted write would. For fault injection.
    pub(crate) fn damage_tail(&mut self, offset: u64, damage: TailDamage) -> Result<()> {
        let bytes = self.backend.read_all()?;
        let tail = usize::try_from(offset)
            .ok()
            .and_then(|at| bytes.get(at..))
            .filter(|tail| !tail.is_empty())
            .ok_or_else(|| GlassError::WalCorrupt("no frame to damage".to_owned()))?;
        let mut damaged = tail.to_vec();
        match damage {
            TailDamage::Truncate(count) => {
                let count = count.clamp(1, damaged.len());
                damaged.truncate(damaged.len() - count);
            }
            TailDamage::FlipBit { from_end, bit } => {
                let at = damaged.len() - from_end.clamp(1, damaged.len());
                damaged[at] ^= 1 << (bit % 8);
            }
        }
        self.backend.truncate(offset)?;
        self.backend.append(&damaged)
    }

    /// Recent frames, oldest first.
    pub fn history(&self) -> Vec<WalEntrySummary> {
        self.history.iter().map(|e| e.summary).collect()
    }

    /// LSN the next record will get.
    pub fn next_lsn(&self) -> u64 {
        self.next_lsn
    }

    /// Highest durable LSN.
    pub fn last_synced_lsn(&self) -> u64 {
        self.last_synced_lsn
    }

    /// Id the next transaction will get.
    pub fn next_tx_id(&self) -> u64 {
        self.next_tx_id
    }

    /// Length of the log in bytes.
    pub fn len(&self) -> u64 {
        self.backend.len()
    }

    /// Whether the log has no bytes.
    pub fn is_empty(&self) -> bool {
        self.backend.is_empty()
    }

    /// Read access to the backend.
    pub fn backend(&self) -> &W {
        &self.backend
    }

    /// Releases the backend.
    pub fn into_backend(self) -> W {
        self.backend
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wal::MemoryWalBackend;

    #[test]
    fn numbers_frames_and_tracks_durability() {
        let mut wal = WalManager::new(MemoryWalBackend::new());
        assert_eq!(
            wal.append_frame(1, WalRecordType::Begin, 0, &[]).unwrap(),
            1
        );
        assert_eq!((wal.next_tx_id(), wal.last_synced_lsn()), (2, 0));
        assert!(!wal.history()[0].synced);
        wal.sync().unwrap();
        assert_eq!(wal.last_synced_lsn(), 1);
        assert!(wal.history()[0].synced);

        let offset = wal.len();
        wal.append_frame(1, WalRecordType::Commit, 0, &[]).unwrap();
        wal.truncate(offset).unwrap();
        assert_eq!(wal.history().len(), 1);
        // LSNs are never reused, even after a truncation.
        assert_eq!(wal.next_lsn(), 3);

        wal.truncate_after_checkpoint().unwrap();
        assert!(wal.is_empty());
        assert!(wal.history()[0].checkpointed);
    }

    #[test]
    fn scan_stops_at_the_first_invalid_frame() {
        let mut wal = WalManager::new(MemoryWalBackend::new());
        for tx in 1..=3 {
            wal.append_frame(tx, WalRecordType::Begin, 0, &[]).unwrap();
        }
        let mut bytes = wal.into_backend().bytes().to_vec();
        let frame_len = bytes.len() / 3;
        bytes[frame_len + 2] ^= 0xFF;
        let mut wal = WalManager::new(MemoryWalBackend::from_bytes(bytes));
        let scan = wal.read_frames().unwrap();
        assert_eq!(scan.frames.len(), 1);
        assert_eq!(scan.valid_len, frame_len as u64);
        assert_eq!(scan.tail_error, Some(FrameError::CorruptCrc));
        assert!(scan.has_corrupt_tail());
    }

    #[test]
    fn history_is_bounded() {
        let mut wal = WalManager::new(MemoryWalBackend::new());
        for tx in 1..=HISTORY_LIMIT as u64 + 10 {
            wal.append_frame(tx, WalRecordType::Begin, 0, &[]).unwrap();
        }
        assert_eq!(wal.history().len(), HISTORY_LIMIT);
        assert_eq!(wal.history()[0].lsn, 11);
    }
}
