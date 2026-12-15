use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// RAII wrapper for atomic temporary file writes; deletes uncommitted temp files on drop.
pub struct AtomicFileWriter {
    temp_path: PathBuf,
    target_path: PathBuf,
    writer: Option<BufWriter<File>>,
    committed: bool,
}

impl AtomicFileWriter {
    /// Default buffer size (4 MiB).
    pub const DEFAULT_BUFFER_SIZE: usize = 4 * 1024 * 1024;

    pub fn new(target_path: &Path) -> io::Result<Self> {
        Self::with_buffer_size(target_path, Self::DEFAULT_BUFFER_SIZE)
    }

    pub fn with_buffer_size(target_path: &Path, buffer_size: usize) -> io::Result<Self> {
        let target_path = target_path.to_path_buf();
        let parent_dir = target_path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Target path has no parent directory",
            )
        })?;

        if !parent_dir.as_os_str().is_empty() {
            std::fs::create_dir_all(parent_dir)?;
        }

        let temp_filename = format!(".archive-helper-{}.tmp", fastrand::u64(..));
        let temp_path = parent_dir.join(temp_filename);

        let mut open_opts = OpenOptions::new();
        open_opts.write(true).create_new(true);

        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_SEQUENTIAL_SCAN;
            open_opts.custom_flags(FILE_FLAG_SEQUENTIAL_SCAN);
        }

        let file = open_opts.open(&temp_path)?;

        crate::journal::register_temp_file(&temp_path);

        let writer = BufWriter::with_capacity(buffer_size, file);

        Ok(Self {
            temp_path,
            target_path,
            writer: Some(writer),
            committed: false,
        })
    }

    /// Preallocates disk clusters for the temporary file as a non-fatal hint.
    ///
    /// Should be called on the underlying file handle before buffering writes.
    pub fn preallocate(&mut self, size: u64) {
        if size == 0 || size > i64::MAX as u64 {
            return;
        }
        #[cfg(windows)]
        if let Some(ref writer) = self.writer {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Foundation::HANDLE;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_ALLOCATION_INFO, FileAllocationInfo, SetFileInformationByHandle,
            };

            let handle = writer.get_ref().as_raw_handle() as HANDLE;
            let info = FILE_ALLOCATION_INFO {
                AllocationSize: size as i64,
            };
            // FileAllocationInfo == 5i32
            let _ = unsafe {
                SetFileInformationByHandle(
                    handle,
                    FileAllocationInfo,
                    &info as *const FILE_ALLOCATION_INFO as *const std::ffi::c_void,
                    std::mem::size_of::<FILE_ALLOCATION_INFO>() as u32,
                )
            };
        }
    }

    /// Flushes buffered writes and sets the underlying file's logical length.
    /// Used when rolling back a partially streamed entry so no trailing data remains.
    pub fn set_len(&mut self, size: u64) -> io::Result<()> {
        if let Some(ref mut w) = self.writer {
            w.flush()?;
            w.get_ref().set_len(size)?;
        }
        Ok(())
    }

    /// Returns a reference to the temporary file path.
    pub fn temp_path(&self) -> &Path {
        &self.temp_path
    }

    /// Returns a reference to the target destination path.
    pub fn target_path(&self) -> &Path {
        &self.target_path
    }

    /// Flushes all remaining buffers, closes the file handle, and atomically moves
    /// the temporary file to the final destination path.
    pub fn commit(mut self) -> io::Result<PathBuf> {
        if let Some(mut w) = self.writer.take() {
            w.flush()?;
        }
        // Close the handle before renaming so Windows does not reject the move.
        if let Ok(meta) = std::fs::metadata(&self.target_path) {
            let mut perm = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            if perm.readonly() {
                perm.set_readonly(false);
                let _ = std::fs::set_permissions(&self.target_path, perm);
            }
        }

        std::fs::rename(&self.temp_path, &self.target_path)?;
        self.committed = true;
        crate::journal::unregister_temp_file(&self.temp_path);
        Ok(self.target_path.clone())
    }

    /// Explicitly aborts and cleans up the temporary file immediately.
    pub fn abort(mut self) {
        self.cleanup();
    }

    fn cleanup(&mut self) {
        if !self.committed {
            self.writer.take();
            if self.temp_path.exists() {
                let _ = std::fs::remove_file(&self.temp_path);
            }
            crate::journal::unregister_temp_file(&self.temp_path);
        }
    }
}

impl Write for AtomicFileWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &mut self.writer {
            Some(w) => w.write(buf),
            None => Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "Writer already closed",
            )),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.writer {
            Some(w) => w.flush(),
            None => Ok(()),
        }
    }
}

impl Seek for AtomicFileWriter {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match &mut self.writer {
            Some(w) => w.seek(pos),
            None => Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "Writer already closed",
            )),
        }
    }
}

impl Drop for AtomicFileWriter {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_atomic_write_commit() -> io::Result<()> {
        let dir = tempdir()?;
        let target = dir.path().join("output.zip");

        let mut writer = AtomicFileWriter::new(&target)?;
        writer.write_all(b"PK\x03\x04testdata")?;
        let output = writer.commit()?;

        assert_eq!(output, target);
        assert!(target.exists());
        let content = std::fs::read(&target)?;
        assert_eq!(content, b"PK\x03\x04testdata");
        Ok(())
    }

    #[test]
    fn test_atomic_write_abort_on_drop() -> io::Result<()> {
        let dir = tempdir()?;
        let target = dir.path().join("aborted.zip");

        {
            let mut writer = AtomicFileWriter::new(&target)?;
            writer.write_all(b"partial corrupted data")?;
        }

        assert!(
            !target.exists(),
            "Target file must not exist if uncommitted"
        );
        let remaining_files: Vec<_> = std::fs::read_dir(dir.path())?.collect();
        assert!(
            remaining_files.is_empty(),
            "Temp file should be cleanly removed on drop"
        );
        Ok(())
    }

    #[test]
    fn test_atomic_preallocate_and_seek() -> io::Result<()> {
        let dir = tempdir()?;
        let target = dir.path().join("seek_prealloc.zip");

        let mut writer = AtomicFileWriter::new(&target)?;
        writer.preallocate(1024 * 1024);
        writer.preallocate(u64::MAX); // Must be safely ignored (> i64::MAX)
        writer.write_all(b"AAAA_BBBB")?;
        writer.seek(SeekFrom::Start(5))?;
        writer.write_all(b"CCCC")?;
        writer.commit()?;

        let content = std::fs::read(&target)?;
        assert_eq!(content, b"AAAA_CCCC");
        Ok(())
    }
}
