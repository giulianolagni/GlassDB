//! Binary layout of one WAL frame (little-endian).
//!
//! ```text
//! [0..8]    lsn          u64
//! [8..16]   tx_id        u64
//! [16]      record_type  u8
//! [17..21]  page_id      u32
//! [21..25]  payload_len  u32
//! [25..]    payload      payload_len bytes
//! then      crc32        u32, over every byte above
//! ```

use serde::{Deserialize, Serialize};

use crate::error::{GlassError, Result};
use crate::storage::{PageId, PAGE_SIZE};

/// Bytes before the payload.
pub const FRAME_HEADER_SIZE: usize = 8 + 8 + 1 + 4 + 4;
/// Bytes of the trailing checksum.
pub const FRAME_CRC_SIZE: usize = 4;
/// Largest payload any record carries: one page image.
pub const MAX_PAYLOAD_LEN: usize = PAGE_SIZE;

/// Kind of a WAL record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WalRecordType {
    /// A transaction started.
    Begin = 1,
    /// Full image of a page after being written.
    PageWrite = 2,
    /// The transaction is committed once this record is durable.
    Commit = 3,
    /// The transaction was abandoned.
    Rollback = 4,
    /// Everything before this record is durable in the database file.
    Checkpoint = 5,
}

impl WalRecordType {
    /// Upper snake case name, as used in telemetry.
    pub fn name(self) -> &'static str {
        match self {
            Self::Begin => "BEGIN",
            Self::PageWrite => "PAGE_WRITE",
            Self::Commit => "COMMIT",
            Self::Rollback => "ROLLBACK",
            Self::Checkpoint => "CHECKPOINT",
        }
    }

    /// Parses the on-disk tag.
    pub fn from_u8(tag: u8) -> Option<Self> {
        match tag {
            1 => Some(Self::Begin),
            2 => Some(Self::PageWrite),
            3 => Some(Self::Commit),
            4 => Some(Self::Rollback),
            5 => Some(Self::Checkpoint),
            _ => None,
        }
    }

    /// The payload length this kind of record must have.
    fn payload_len(self) -> usize {
        match self {
            Self::PageWrite => PAGE_SIZE,
            Self::Begin | Self::Commit | Self::Rollback | Self::Checkpoint => 0,
        }
    }
}

/// Why the bytes at some position are not a valid frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// The log ends before the frame does.
    #[error("incomplete frame")]
    Incomplete,
    /// The stored checksum does not match the content.
    #[error("checksum mismatch")]
    CorruptCrc,
    /// The checksum is right but the record type is unknown.
    #[error("invalid record type {0}")]
    InvalidRecordType(u8),
    /// The payload length is impossible for this frame.
    #[error("invalid payload length {0}")]
    InvalidPayloadLength(u32),
}

/// A decoded WAL frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalFrame {
    /// Log sequence number, strictly increasing.
    pub lsn: u64,
    /// Owning transaction, `0` for checkpoints.
    pub tx_id: u64,
    /// Kind of record.
    pub record_type: WalRecordType,
    /// Page of a `PageWrite`, otherwise `0`.
    pub page_id: PageId,
    /// Page image of a `PageWrite`, otherwise empty.
    pub payload: Vec<u8>,
}

fn read_array<const N: usize>(bytes: &[u8], offset: usize) -> Option<[u8; N]> {
    let end = offset.checked_add(N)?;
    bytes.get(offset..end)?.try_into().ok()
}

/// The fixed fields of a frame, read without any validation.
pub(super) struct RawHeader {
    pub lsn: u64,
    pub tx_id: u64,
    pub record_type: u8,
    pub page_id: PageId,
    pub payload_len: u32,
}

impl RawHeader {
    pub(super) fn read(bytes: &[u8]) -> Option<Self> {
        Some(Self {
            lsn: u64::from_le_bytes(read_array(bytes, 0)?),
            tx_id: u64::from_le_bytes(read_array(bytes, 8)?),
            record_type: u8::from_le_bytes(read_array(bytes, 16)?),
            page_id: u32::from_le_bytes(read_array(bytes, 17)?),
            payload_len: u32::from_le_bytes(read_array(bytes, 21)?),
        })
    }
}

/// The checksum over header and payload.
fn checksum_parts(header: &[u8], payload: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(header);
    hasher.update(payload);
    hasher.finalize()
}

fn header_bytes(
    lsn: u64,
    tx_id: u64,
    record_type: WalRecordType,
    page_id: PageId,
    payload_len: usize,
) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(FRAME_HEADER_SIZE + payload_len + FRAME_CRC_SIZE);
    bytes.extend_from_slice(&lsn.to_le_bytes());
    bytes.extend_from_slice(&tx_id.to_le_bytes());
    bytes.push(record_type as u8);
    bytes.extend_from_slice(&page_id.to_le_bytes());
    // Callers bound the length by `MAX_PAYLOAD_LEN`.
    bytes.extend_from_slice(&(payload_len as u32).to_le_bytes());
    bytes
}

/// Serializes a frame without taking ownership of the payload.
pub(super) fn encode_parts(
    lsn: u64,
    tx_id: u64,
    record_type: WalRecordType,
    page_id: PageId,
    payload: &[u8],
) -> Result<Vec<u8>> {
    if payload.len() != record_type.payload_len() {
        return Err(GlassError::WalCorrupt(format!(
            "{record_type:?} record cannot carry {} payload bytes",
            payload.len()
        )));
    }
    let mut bytes = header_bytes(lsn, tx_id, record_type, page_id, payload.len());
    bytes.extend_from_slice(payload);
    let crc = crc32fast::hash(&bytes);
    bytes.extend_from_slice(&crc.to_le_bytes());
    Ok(bytes)
}

impl WalFrame {
    /// Serialized form, checksum included.
    pub fn encode(&self) -> Result<Vec<u8>> {
        encode_parts(
            self.lsn,
            self.tx_id,
            self.record_type,
            self.page_id,
            &self.payload,
        )
    }

    /// The `crc32` this frame is stored with.
    pub fn checksum(&self) -> u32 {
        let header = header_bytes(
            self.lsn,
            self.tx_id,
            self.record_type,
            self.page_id,
            self.payload.len(),
        );
        checksum_parts(&header, &self.payload)
    }

    /// Decodes the frame at the start of `bytes`, returning it with the number
    /// of bytes it occupies.
    pub fn decode(bytes: &[u8]) -> std::result::Result<(Self, usize), FrameError> {
        let header = RawHeader::read(bytes).ok_or(FrameError::Incomplete)?;
        let bad_length = FrameError::InvalidPayloadLength(header.payload_len);
        // Bounded before any arithmetic: `usize` is 32 bits on wasm.
        let payload_len = usize::try_from(header.payload_len)
            .ok()
            .filter(|&len| len <= MAX_PAYLOAD_LEN)
            .ok_or(bad_length)?;
        let body = FRAME_HEADER_SIZE + payload_len;
        let stored = read_array(bytes, body)
            .map(u32::from_le_bytes)
            .ok_or(FrameError::Incomplete)?;
        if crc32fast::hash(&bytes[..body]) != stored {
            return Err(FrameError::CorruptCrc);
        }
        let record_type = WalRecordType::from_u8(header.record_type)
            .ok_or(FrameError::InvalidRecordType(header.record_type))?;
        if payload_len != record_type.payload_len() {
            return Err(bad_length);
        }
        let frame = Self {
            lsn: header.lsn,
            tx_id: header.tx_id,
            record_type,
            page_id: header.page_id,
            payload: bytes[FRAME_HEADER_SIZE..body].to_vec(),
        };
        Ok((frame, body + FRAME_CRC_SIZE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page_write() -> WalFrame {
        WalFrame {
            lsn: 0x0102_0304_0506_0708,
            tx_id: 9,
            record_type: WalRecordType::PageWrite,
            page_id: 0x0A0B_0C0D,
            payload: vec![0x5A; PAGE_SIZE],
        }
    }

    #[test]
    fn layout_is_little_endian_at_exact_offsets() {
        let bytes = page_write().encode().unwrap();
        assert_eq!(bytes.len(), 25 + PAGE_SIZE + 4);
        assert_eq!(bytes[0..8], [8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(bytes[8..16], [9, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(bytes[16], 2);
        assert_eq!(bytes[17..21], [0x0D, 0x0C, 0x0B, 0x0A]);
        assert_eq!(bytes[21..25], [0x00, 0x10, 0, 0]);
        assert_eq!(bytes[25..25 + PAGE_SIZE], [0x5A; PAGE_SIZE]);
        let crc = crc32fast::hash(&bytes[..25 + PAGE_SIZE]);
        assert_eq!(bytes[25 + PAGE_SIZE..], crc.to_le_bytes());
        assert_eq!(page_write().checksum(), crc);
    }

    #[test]
    fn round_trips_and_reports_bytes_consumed() {
        let frame = page_write();
        let mut bytes = frame.encode().unwrap();
        let len = bytes.len();
        bytes.extend_from_slice(&[1, 2, 3]);
        assert_eq!(WalFrame::decode(&bytes), Ok((frame, len)));
    }

    #[test]
    fn every_truncation_is_incomplete() {
        let bytes = page_write().encode().unwrap();
        for len in 0..bytes.len() {
            assert_eq!(
                WalFrame::decode(&bytes[..len]),
                Err(FrameError::Incomplete),
                "length {len}"
            );
        }
    }

    #[test]
    fn any_flipped_byte_is_rejected() {
        let bytes = page_write().encode().unwrap();
        for at in 0..bytes.len() {
            let mut damaged = bytes.clone();
            damaged[at] ^= 0x01;
            assert!(WalFrame::decode(&damaged).is_err(), "byte {at}");
        }
    }

    #[test]
    fn distinguishes_type_and_length_errors() {
        let mut frame = page_write();
        frame.payload.pop();
        assert!(matches!(frame.encode(), Err(GlassError::WalCorrupt(_))));

        let commit = encode_parts(1, 1, WalRecordType::Commit, 0, &[]).unwrap();
        let reseal = |at: usize, value: u8| {
            let mut bytes = commit.clone();
            bytes[at] = value;
            let body = bytes.len() - FRAME_CRC_SIZE;
            let crc = crc32fast::hash(&bytes[..body]);
            bytes[body..].copy_from_slice(&crc.to_le_bytes());
            WalFrame::decode(&bytes).unwrap_err()
        };
        assert_eq!(reseal(16, 9), FrameError::InvalidRecordType(9));
        assert_eq!(reseal(16, 2), FrameError::InvalidPayloadLength(0));

        let mut huge = commit.clone();
        huge[21..25].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            WalFrame::decode(&huge),
            Err(FrameError::InvalidPayloadLength(u32::MAX))
        );
    }
}
