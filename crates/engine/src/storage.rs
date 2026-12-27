//! Page-granular storage abstraction and its backends.

use crate::error::{GlassError, Result};

/// Size in bytes of every page.
pub const PAGE_SIZE: usize = 4096;

/// Zero-based page number.
pub type PageId = u32;

/// Raw contents of one page.
pub type PageData = [u8; PAGE_SIZE];

/// Where pages live. Every byte of engine I/O goes through this trait.
pub trait StorageBackend {
    /// Reads an existing page (`page_id < page_count`).
    fn read_page(&mut self, page_id: PageId, buf: &mut PageData) -> Result<()>;
    /// Overwrites a page, or appends one when `page_id == page_count`.
    fn write_page(&mut self, page_id: PageId, data: &PageData) -> Result<()>;
    /// Makes all previous writes durable.
    fn sync(&mut self) -> Result<()>;
    /// Number of pages currently stored.
    fn page_count(&self) -> u32;
    /// Resizes to exactly `page_count` pages; new pages are zeroed.
    fn truncate(&mut self, page_count: u32) -> Result<()>;
}

fn check_read(page_id: PageId, page_count: u32) -> Result<()> {
    if page_id < page_count {
        Ok(())
    } else {
        Err(GlassError::PageOutOfBounds {
            page_id,
            page_count,
        })
    }
}

/// Returns the page count after writing `page_id`.
fn count_after_write(page_id: PageId, page_count: u32) -> Result<u32> {
    let out_of_bounds = GlassError::PageOutOfBounds {
        page_id,
        page_count,
    };
    if page_id < page_count {
        Ok(page_count)
    } else if page_id == page_count {
        page_count.checked_add(1).ok_or(out_of_bounds)
    } else {
        Err(out_of_bounds)
    }
}

/// Volatile backend, available on every target.
#[derive(Debug, Clone, Default)]
pub struct MemoryBackend {
    pages: Vec<PageData>,
}

impl MemoryBackend {
    /// Creates an empty backend.
    pub fn new() -> Self {
        Self::default()
    }
}

impl StorageBackend for MemoryBackend {
    fn read_page(&mut self, page_id: PageId, buf: &mut PageData) -> Result<()> {
        check_read(page_id, self.page_count())?;
        buf.copy_from_slice(&self.pages[page_id as usize]);
        Ok(())
    }

    fn write_page(&mut self, page_id: PageId, data: &PageData) -> Result<()> {
        count_after_write(page_id, self.page_count())?;
        match self.pages.get_mut(page_id as usize) {
            Some(page) => page.copy_from_slice(data),
            None => self.pages.push(*data),
        }
        Ok(())
    }

    fn sync(&mut self) -> Result<()> {
        Ok(())
    }

    fn page_count(&self) -> u32 {
        // Writes and truncates are bounded by `u32`, so this cannot truncate.
        self.pages.len() as u32
    }

    fn truncate(&mut self, page_count: u32) -> Result<()> {
        self.pages.resize(page_count as usize, [0; PAGE_SIZE]);
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use file::FileBackend;

#[cfg(not(target_arch = "wasm32"))]
mod file {
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::path::Path;

    use super::{check_read, count_after_write, PageData, PageId, StorageBackend, PAGE_SIZE};
    use crate::error::{GlassError, Result};

    fn offset(page_id: PageId) -> u64 {
        u64::from(page_id) * PAGE_SIZE as u64
    }

    /// Native file-backed storage.
    #[derive(Debug)]
    pub struct FileBackend {
        file: File,
        page_count: u32,
    }

    impl FileBackend {
        /// Opens or creates the file. Its length must be a multiple of
        /// [`PAGE_SIZE`].
        pub fn open(path: impl AsRef<Path>) -> Result<Self> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)?;
            let len = file.metadata()?.len();
            if len % PAGE_SIZE as u64 != 0 {
                return Err(GlassError::CorruptPage(format!(
                    "file length {len} is not a multiple of {PAGE_SIZE}"
                )));
            }
            let page_count = u32::try_from(len / PAGE_SIZE as u64).map_err(|_| {
                GlassError::CorruptPage(format!("file length {len} exceeds the page limit"))
            })?;
            Ok(Self { file, page_count })
        }
    }

    impl StorageBackend for FileBackend {
        fn read_page(&mut self, page_id: PageId, buf: &mut PageData) -> Result<()> {
            check_read(page_id, self.page_count)?;
            self.file.seek(SeekFrom::Start(offset(page_id)))?;
            self.file.read_exact(buf)?;
            Ok(())
        }

        fn write_page(&mut self, page_id: PageId, data: &PageData) -> Result<()> {
            let new_count = count_after_write(page_id, self.page_count)?;
            self.file.seek(SeekFrom::Start(offset(page_id)))?;
            self.file.write_all(data)?;
            self.page_count = new_count;
            Ok(())
        }

        fn sync(&mut self) -> Result<()> {
            self.file.sync_all()?;
            Ok(())
        }

        fn page_count(&self) -> u32 {
            self.page_count
        }

        fn truncate(&mut self, page_count: u32) -> Result<()> {
            self.file.set_len(offset(page_count))?;
            self.page_count = page_count;
            Ok(())
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Unique temporary file, removed on drop (also when a test fails).
    pub struct TempFile(pub PathBuf);

    impl TempFile {
        pub fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let name = format!(
                "glassdb-test-{}-{}.db",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(name);
            let _ = std::fs::remove_file(&path);
            Self(path)
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::TempFile;
    use super::*;

    fn pattern(seed: u8) -> PageData {
        let mut page = [0; PAGE_SIZE];
        for (i, byte) in page.iter_mut().enumerate() {
            *byte = seed.wrapping_add((i % 251) as u8);
        }
        page
    }

    fn exercise(backend: &mut impl StorageBackend) {
        let mut buf = [0; PAGE_SIZE];
        assert_eq!(backend.page_count(), 0);
        assert!(matches!(
            backend.read_page(0, &mut buf),
            Err(GlassError::PageOutOfBounds { .. })
        ));
        assert!(matches!(
            backend.write_page(1, &buf),
            Err(GlassError::PageOutOfBounds { .. })
        ));

        backend.write_page(0, &pattern(1)).unwrap();
        backend.write_page(1, &pattern(2)).unwrap();
        backend.write_page(0, &pattern(3)).unwrap();
        backend.sync().unwrap();
        assert_eq!(backend.page_count(), 2);
        backend.read_page(0, &mut buf).unwrap();
        assert_eq!(buf, pattern(3));
        backend.read_page(1, &mut buf).unwrap();
        assert_eq!(buf, pattern(2));

        backend.truncate(1).unwrap();
        assert_eq!(backend.page_count(), 1);
        assert!(backend.read_page(1, &mut buf).is_err());
        backend.truncate(3).unwrap();
        assert_eq!(backend.page_count(), 3);
        backend.read_page(2, &mut buf).unwrap();
        assert_eq!(buf, [0; PAGE_SIZE]);
    }

    #[test]
    fn memory_backend_round_trip_bounds_and_truncate() {
        exercise(&mut MemoryBackend::new());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn file_backend_round_trip_bounds_and_truncate() {
        let temp = TempFile::new();
        exercise(&mut FileBackend::open(&temp.0).unwrap());
        let len = std::fs::metadata(&temp.0).unwrap().len();
        assert_eq!(len, 3 * PAGE_SIZE as u64);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn file_backend_persists_across_reopen() {
        let temp = TempFile::new();
        {
            let mut backend = FileBackend::open(&temp.0).unwrap();
            backend.write_page(0, &pattern(7)).unwrap();
            backend.write_page(1, &pattern(8)).unwrap();
            backend.sync().unwrap();
        }
        let mut backend = FileBackend::open(&temp.0).unwrap();
        assert_eq!(backend.page_count(), 2);
        let mut buf = [0; PAGE_SIZE];
        backend.read_page(1, &mut buf).unwrap();
        assert_eq!(buf, pattern(8));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn file_backend_rejects_partial_page() {
        let temp = TempFile::new();
        std::fs::write(&temp.0, vec![0u8; PAGE_SIZE + 1]).unwrap();
        assert!(matches!(
            FileBackend::open(&temp.0),
            Err(GlassError::CorruptPage(_))
        ));
    }
}
