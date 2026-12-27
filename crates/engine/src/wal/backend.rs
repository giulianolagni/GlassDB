//! Append-only byte storage for the log.

use crate::error::Result;

/// Where the WAL lives. Every byte of log I/O goes through this trait.
pub trait WalBackend {
    /// Appends bytes at the end of the log.
    fn append(&mut self, bytes: &[u8]) -> Result<()>;
    /// Returns the whole log.
    fn read_all(&mut self) -> Result<Vec<u8>>;
    /// Makes all previous appends durable.
    fn sync(&mut self) -> Result<()>;
    /// Shortens the log to `len` bytes. A longer `len` changes nothing.
    fn truncate(&mut self, len: u64) -> Result<()>;
    /// Length of the log in bytes.
    fn len(&self) -> u64;
    /// Whether the log has no bytes.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Volatile log, available on every target.
///
/// It keeps unsynced bytes after a simulated crash, which is what a process
/// crash does; use [`Self::discard_unsynced`] to model a power loss.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryWalBackend {
    bytes: Vec<u8>,
    synced_len: usize,
}

impl MemoryWalBackend {
    /// Creates an empty log.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a log that already holds `bytes`, considered durable.
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        let synced_len = bytes.len();
        Self { bytes, synced_len }
    }

    /// Current content.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Bytes covered by the last [`WalBackend::sync`].
    pub fn synced_len(&self) -> usize {
        self.synced_len
    }

    /// Independent copy of the log as it is now.
    pub fn snapshot(&self) -> Self {
        self.clone()
    }

    /// Drops everything appended after the last sync.
    pub fn discard_unsynced(&mut self) {
        self.bytes.truncate(self.synced_len);
    }

    /// Removes the last `count` bytes, as a torn write would.
    pub fn chop_tail(&mut self, count: usize) {
        self.bytes.truncate(self.bytes.len().saturating_sub(count));
        self.synced_len = self.synced_len.min(self.bytes.len());
    }

    /// Flips bit `bit % 8` of the byte `from_end` positions before the end
    /// (`1` is the last byte). Returns `false` if there is no such byte.
    pub fn flip_bit(&mut self, from_end: usize, bit: u8) -> bool {
        let byte = self
            .bytes
            .len()
            .checked_sub(from_end)
            .and_then(|at| self.bytes.get_mut(at));
        match byte {
            Some(byte) => {
                *byte ^= 1 << (bit % 8);
                true
            }
            None => false,
        }
    }
}

impl WalBackend for MemoryWalBackend {
    fn append(&mut self, bytes: &[u8]) -> Result<()> {
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    fn read_all(&mut self) -> Result<Vec<u8>> {
        Ok(self.bytes.clone())
    }

    fn sync(&mut self) -> Result<()> {
        self.synced_len = self.bytes.len();
        Ok(())
    }

    fn truncate(&mut self, len: u64) -> Result<()> {
        if let Ok(len) = usize::try_from(len) {
            self.bytes.truncate(len);
            self.synced_len = self.synced_len.min(self.bytes.len());
        }
        Ok(())
    }

    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use file::FileWalBackend;

#[cfg(not(target_arch = "wasm32"))]
mod file {
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::path::Path;

    use super::WalBackend;
    use crate::error::Result;

    /// Native file-backed log.
    #[derive(Debug)]
    pub struct FileWalBackend {
        file: File,
        len: u64,
    }

    impl FileWalBackend {
        /// Opens or creates the log file.
        pub fn open(path: impl AsRef<Path>) -> Result<Self> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)?;
            let len = file.metadata()?.len();
            Ok(Self { file, len })
        }
    }

    impl WalBackend for FileWalBackend {
        fn append(&mut self, bytes: &[u8]) -> Result<()> {
            self.file.seek(SeekFrom::Start(self.len))?;
            self.file.write_all(bytes)?;
            self.len += bytes.len() as u64;
            Ok(())
        }

        fn read_all(&mut self) -> Result<Vec<u8>> {
            let mut bytes = Vec::new();
            self.file.seek(SeekFrom::Start(0))?;
            self.file.read_to_end(&mut bytes)?;
            Ok(bytes)
        }

        fn sync(&mut self) -> Result<()> {
            self.file.sync_all()?;
            Ok(())
        }

        fn truncate(&mut self, len: u64) -> Result<()> {
            // Bytes of a failed append may lie beyond `self.len`: cut them too.
            let len = len.min(self.len);
            self.file.set_len(len)?;
            self.len = len;
            self.file.sync_all()?;
            Ok(())
        }

        fn len(&self) -> u64 {
            self.len
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exercise(wal: &mut impl WalBackend) {
        assert!(wal.is_empty());
        wal.append(b"hello ").unwrap();
        wal.append(b"world").unwrap();
        wal.sync().unwrap();
        assert_eq!((wal.len(), wal.read_all().unwrap().len()), (11, 11));
        wal.truncate(5).unwrap();
        wal.truncate(100).unwrap();
        wal.append(b"!").unwrap();
        assert_eq!(wal.read_all().unwrap(), b"hello!");
    }

    #[test]
    fn memory_wal_appends_and_truncates() {
        exercise(&mut MemoryWalBackend::new());
    }

    #[test]
    fn memory_wal_damage_helpers() {
        let mut wal = MemoryWalBackend::from_bytes(vec![0, 0, 0]);
        assert!(wal.flip_bit(1, 0));
        assert!(!wal.flip_bit(4, 0));
        assert!(!wal.flip_bit(0, 0));
        assert_eq!(wal.bytes(), [0, 0, 1]);
        wal.append(&[9]).unwrap();
        wal.discard_unsynced();
        wal.chop_tail(2);
        assert_eq!((wal.bytes(), wal.synced_len()), (&[0u8][..], 1));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn file_wal_appends_truncates_and_persists() {
        let temp = crate::storage::test_support::TempFile::new();
        exercise(&mut FileWalBackend::open(&temp.0).unwrap());
        let mut reopened = FileWalBackend::open(&temp.0).unwrap();
        assert_eq!(reopened.len(), 6);
        assert_eq!(reopened.read_all().unwrap(), b"hello!");
    }
}
