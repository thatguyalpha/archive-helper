use crate::error::{ArchiveError, ArchiveWarning};
use crate::fs::{
    normalize_extended_path, normalize_output_path, open_resilient_read, strip_extended_prefix,
    validate_archive_name,
};
use crate::multipart::{MultiVolumeReader, VolumeKind, ZipSourceReader};
use crate::progress::{CancellationToken, OperationStage, ProgressUpdate, SharedProgress};
use crate::zip::BufferPool;
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::HashSet;
use std::fs::{File, FileTimes};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use zip::read::ZipArchiveMetadata;
use zip::{CompressionMethod, DateTime, HasZipMetadata, ZipArchive, ZipReadOptions};

const WORKER_READ_BUF_SIZE: usize = 512 * 1024;
const WORKER_STAGING_BUF_SIZE: usize = 4 * 1024 * 1024;
const PREALLOC_THRESHOLD_BYTES: u64 = 4 * 1024 * 1024;
const STREAM_LARGE_THRESHOLD_BYTES: u64 = 16 * 1024 * 1024;
const MAX_IN_FLIGHT_EXTRACT_BYTES: usize = 128 * 1024 * 1024;
const LARGE_PIPE_CHUNK_SIZE: usize = 8 * 1024 * 1024;

/// Options for archive extraction.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct UnzipOptions {
    /// Delete original archive file after successful extraction.
    pub delete_original: bool,
    /// Extract into a subfolder named after the archive (keep_top_dir = true),
    /// or directly into the destination directory (keep_top_dir = false).
    pub keep_top_dir: bool,
    /// Destination directory (defaults to archive's parent directory).
    pub destination_dir: Option<PathBuf>,
    /// Preserve entry modified timestamps onto extracted files.
    pub keep_mtime: bool,
    /// Number of worker threads for parallel extraction (None = auto-detect CPU cores).
    pub max_threads: Option<usize>,
    /// Optional decryption password for encrypted `.zip`, `.7z`, and `.rar` archives.
    #[serde(default)]
    pub password: Option<String>,
}

impl Default for UnzipOptions {
    fn default() -> Self {
        Self {
            delete_original: false,
            keep_top_dir: true,
            destination_dir: None,
            keep_mtime: true,
            max_threads: None,
            password: None,
        }
    }
}

/// Metadata summary of an extraction operation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ExtractResult {
    /// Directory where contents were extracted
    pub output_dir: PathBuf,
    /// Total bytes extracted
    pub bytes_extracted: u64,
    /// Number of files extracted
    pub files_extracted: usize,
    /// Total files in archive
    pub total_files: usize,
    /// Elapsed time for extraction
    pub elapsed: Duration,
    /// Warnings captured during extraction
    pub warnings: Vec<ArchiveWarning>,
}

/// A seek-preserving buffered file reader.
///
/// Unlike `std::io::BufReader`, `SeekFrom::Start` and `SeekFrom::Current` never
/// discard the in-memory buffer. Seeks that land within the currently buffered
/// `[buf_start_pos .. buf_start_pos + buf_len)` window are served directly from
/// memory with zero syscalls, eliminating read amplification across thousands of
/// small zip entries.
struct BufferedFileReader<R> {
    inner: R,
    buf: Vec<u8>,
    buf_start_pos: u64,
    buf_len: usize,
    pos: u64,
    inner_pos: u64,
}

impl<R: Read + Seek> BufferedFileReader<R> {
    fn new(mut inner: R, capacity: usize) -> std::io::Result<Self> {
        let pos = inner.stream_position()?;
        let cap = capacity.max(4096);
        Ok(Self {
            inner,
            buf: vec![0u8; cap],
            buf_start_pos: 0,
            buf_len: 0,
            pos,
            inner_pos: pos,
        })
    }
}

impl<R: Read + Seek> Read for BufferedFileReader<R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }

        let buf_end = self.buf_start_pos + self.buf_len as u64;
        if self.pos >= self.buf_start_pos && self.pos < buf_end {
            let offset = (self.pos - self.buf_start_pos) as usize;
            let avail = &self.buf[offset..self.buf_len];
            let to_copy = avail.len().min(out.len());
            out[..to_copy].copy_from_slice(&avail[..to_copy]);
            self.pos += to_copy as u64;
            return Ok(to_copy);
        }

        if self.inner_pos != self.pos {
            self.inner.seek(SeekFrom::Start(self.pos))?;
            self.inner_pos = self.pos;
        }

        // Bypass the small read-ahead buffer for large reads.
        if out.len() >= self.buf.len() {
            let n = self.inner.read(out)?;
            self.pos += n as u64;
            self.inner_pos += n as u64;
            return Ok(n);
        }

        self.buf_len = 0;
        let n = self.inner.read(&mut self.buf)?;
        self.buf_start_pos = self.pos;
        self.buf_len = n;
        self.inner_pos += n as u64;

        if n == 0 {
            return Ok(0);
        }

        let to_copy = n.min(out.len());
        out[..to_copy].copy_from_slice(&self.buf[..to_copy]);
        self.pos += to_copy as u64;
        Ok(to_copy)
    }
}

impl<R: Read + Seek> Seek for BufferedFileReader<R> {
    fn seek(&mut self, style: SeekFrom) -> std::io::Result<u64> {
        let new_pos = match style {
            SeekFrom::Start(offset) => offset,
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "invalid seek to a negative or overflowing position",
                )
            })?,
            SeekFrom::End(delta) => {
                let end_pos = self.inner.seek(SeekFrom::End(0))?;
                self.inner_pos = end_pos;
                end_pos.checked_add_signed(delta).ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "invalid seek to a negative or overflowing position",
                    )
                })?
            }
        };
        self.pos = new_pos;
        Ok(new_pos)
    }
}

enum ZipSource {
    Single(PathBuf),
    Multi(MultiVolumeReader),
}

impl ZipSource {
    fn open_reader(&self) -> Result<ZipSourceReader, ArchiveError> {
        match self {
            ZipSource::Single(path) => match open_resilient_read(path) {
                Ok(f) => Ok(ZipSourceReader::Single(f)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    Err(ArchiveError::SourceNotFound(path.clone()))
                }
                Err(e) => Err(ArchiveError::Io(e)),
            },
            ZipSource::Multi(reader) => Ok(ZipSourceReader::Multi(reader.clone_handle())),
        }
    }
}

pub(crate) fn inspect_zip_reader<R: Read + Seek>(reader: R) -> Result<(u64, usize), ArchiveError> {
    let buffered = BufferedFileReader::new(reader, WORKER_READ_BUF_SIZE)?;
    let zip = ZipArchive::new(buffered)?;
    let mut bytes = 0u64;
    let mut files = 0usize;
    for i in 0..zip.len() {
        if let Ok(entry) = zip.by_index_data(i)
            && !entry.is_dir()
        {
            bytes += entry.size();
            files += 1;
        }
    }
    Ok((bytes, files))
}

/// Inspects a zip archive's central directory (including split `.z01`/`.zip` and `.zip.001` sets)
/// and returns `(total_uncompressed_bytes, total_files)`.
pub fn inspect_zip(path: &Path) -> Result<(u64, usize), ArchiveError> {
    let resolved = crate::multipart::resolve_archive(path)?;
    if resolved.kind == Some(VolumeKind::ByteSplit) {
        let reader = MultiVolumeReader::from_paths(&resolved.volumes)?;
        return inspect_zip_reader(reader);
    }
    if let Some(prepared) = crate::multipart::prepare_split_zip(&resolved.entry_path)? {
        return inspect_zip_reader(prepared.to_reader());
    }
    if resolved.kind == Some(VolumeKind::SplitZip) {
        return Err(ArchiveError::Other(format!(
            "'{}' is not a multi-volume ZIP matching '{}'",
            strip_extended_prefix(&resolved.entry_path).display(),
            strip_extended_prefix(path).display()
        )));
    }
    let file = open_resilient_read(&resolved.entry_path)?;
    inspect_zip_reader(file)
}

struct EntryDescriptor {
    index: usize,
    enclosed_path: PathBuf,
    is_dir: bool,
    size: u64,
    compressed_size: u64,
    header_start: u64,
    crc32: u32,
    compression_method: CompressionMethod,
    is_encrypted: bool,
    mtime: Option<SystemTime>,
}

fn zip_datetime_to_system_time(dt: DateTime) -> Option<SystemTime> {
    let year = dt.year() as i32;
    let month = time::Month::try_from(dt.month()).ok()?;
    let date = time::Date::from_calendar_date(year, month, dt.day()).ok()?;
    let time = time::Time::from_hms(dt.hour(), dt.minute(), dt.second()).ok()?;
    let pdt = time::PrimitiveDateTime::new(date, time);
    Some(SystemTime::from(pdt.assume_utc()))
}

#[cfg(windows)]
fn preallocate_file(file: &File, size: u64) {
    if size < PREALLOC_THRESHOLD_BYTES {
        return;
    }
    let Ok(alloc_size) = i64::try_from(size) else {
        return;
    };
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        FileAllocationInfo, FILE_ALLOCATION_INFO, SetFileInformationByHandle,
    };
    let info = FILE_ALLOCATION_INFO {
        AllocationSize: alloc_size,
    };
    unsafe {
        let _ = SetFileInformationByHandle(
            file.as_raw_handle() as HANDLE,
            FileAllocationInfo,
            (&raw const info).cast(),
            std::mem::size_of::<FILE_ALLOCATION_INFO>() as u32,
        );
    }
}

#[cfg(not(windows))]
fn preallocate_file(_file: &File, _size: u64) {}

/// Deduplicates directory paths to leaf-only directories so `create_dir_all` is
/// never called redundantly for parent directories.
fn collect_leaf_dirs(descriptors: &[EntryDescriptor]) -> Vec<&Path> {
    let mut dir_set: HashSet<&Path> = HashSet::new();
    for desc in descriptors {
        let rel_dir = if desc.is_dir {
            desc.enclosed_path.as_path()
        } else if let Some(parent) = desc.enclosed_path.parent() {
            parent
        } else {
            continue;
        };
        if !rel_dir.as_os_str().is_empty() {
            dir_set.insert(rel_dir);
        }
    }

    let mut non_leaves: HashSet<&Path> = HashSet::new();
    for &dir in &dir_set {
        let mut cur = dir.parent();
        while let Some(parent) = cur {
            if parent.as_os_str().is_empty() {
                break;
            }
            if !non_leaves.insert(parent) {
                break;
            }
            cur = parent.parent();
        }
    }

    dir_set
        .into_iter()
        .filter(|d| !non_leaves.contains(d))
        .collect()
}

fn is_safe_windows_segment(seg: &str) -> bool {
    if seg.is_empty() || seg == "." || seg == ".." {
        return false;
    }
    if seg.ends_with('.') || seg.ends_with(' ') {
        return false;
    }
    const FORBIDDEN_CHARS: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
    if seg.contains(|c: char| FORBIDDEN_CHARS.contains(&c) || (c as u32) < 32) {
        return false;
    }
    let stem = seg.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    if stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) {
        let last_char = stem.chars().nth(3).unwrap_or('\0');
        if "123456789¹²³".contains(last_char) {
            return false;
        }
    }
    true
}

pub(crate) fn is_safe_entry_path(rel_path: &Path, is_dir: bool) -> bool {
    if !is_dir && rel_path.as_os_str().is_empty() {
        return false;
    }
    for comp in rel_path.components() {
        match comp {
            Component::Normal(os_str) => {
                let seg = os_str.to_string_lossy();
                if !is_safe_windows_segment(&seg) {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

pub(crate) fn sanitize_folder_stem(raw: &str) -> String {
    let trimmed = raw.trim_end_matches(['.', ' ']);
    if validate_archive_name(trimmed).is_ok() {
        trimmed.to_string()
    } else {
        "Extracted".to_string()
    }
}

fn is_meta_reparse_or_symlink(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

pub(crate) fn is_reparse_or_symlink(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(is_meta_reparse_or_symlink(&meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

pub(crate) fn ensure_safe_dir_tree(target_dir: &Path, leaf_dirs: &[&Path]) -> Result<(), ArchiveError> {
    let mut verified_dirs: HashSet<PathBuf> = HashSet::with_capacity(leaf_dirs.len() * 2 + 1);
    verified_dirs.insert(target_dir.to_path_buf());

    for rel_dir in leaf_dirs {
        let mut cur = target_dir.to_path_buf();
        for comp in rel_dir.components() {
            cur.push(comp);
            if verified_dirs.contains(&cur) {
                continue;
            }
            match std::fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if is_meta_reparse_or_symlink(&meta) {
                        return Err(ArchiveError::ZipSlipDetected(
                            rel_dir.to_string_lossy().into_owned(),
                        ));
                    }
                    verified_dirs.insert(cur.clone());
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    match std::fs::create_dir(&cur) {
                        Ok(()) => {
                            verified_dirs.insert(cur.clone());
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                            let meta = std::fs::symlink_metadata(&cur)?;
                            if is_meta_reparse_or_symlink(&meta) {
                                return Err(ArchiveError::ZipSlipDetected(
                                    rel_dir.to_string_lossy().into_owned(),
                                ));
                            }
                            verified_dirs.insert(cur.clone());
                        }
                        Err(err) => return Err(err.into()),
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(())
}

/// Atomically creates a file using OS `CREATE_NEW` flags.
/// If a file with the target name already exists (e.g. during multi-archive extraction
/// with `keep_top_dir = false`), it automatically appends `(1)`, `(2)`, etc.
/// This prevents silent overwrites, avoids `ERROR_SHARING_VIOLATION` across worker threads,
/// and guarantees zero file loss.
pub(crate) fn create_collision_safe_file(base_path: &Path) -> std::io::Result<(File, PathBuf)> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_SEQUENTIAL_SCAN;
        options.custom_flags(FILE_FLAG_SEQUENTIAL_SCAN);
    }

    let is_collision = |err: &std::io::Error, path: &Path| {
        err.kind() == std::io::ErrorKind::AlreadyExists
            || (err.kind() == std::io::ErrorKind::PermissionDenied && path.is_dir())
    };

    match options.open(base_path) {
        Ok(file) => Ok((file, base_path.to_path_buf())),
        Err(e) if is_collision(&e, base_path) => {
            let parent = base_path.parent().unwrap_or_else(|| Path::new("."));
            let stem = base_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("file");
            let ext = base_path.extension().and_then(|e| e.to_str());

            for counter in 1..=100_000 {
                let candidate_name = match ext {
                    Some(extension) => format!("{} ({}).{}", stem, counter, extension),
                    None => format!("{} ({})", stem, counter),
                };
                let candidate_path = parent.join(candidate_name);
                match options.open(&candidate_path) {
                    Ok(file) => return Ok((file, candidate_path)),
                    Err(err) if is_collision(&err, &candidate_path) => continue,
                    Err(err) => return Err(err),
                }
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("Exceeded 100,000 collision attempts for {:?}", base_path),
            ))
        }
        Err(e) => Err(e),
    }
}

struct WorkerState {
    reader: Option<BufferedFileReader<ZipSourceReader>>,
    staging_buf: Vec<u8>,
}

impl WorkerState {
    fn new() -> Self {
        Self {
            reader: None,
            staging_buf: vec![0u8; WORKER_STAGING_BUF_SIZE],
        }
    }

    fn split_mut(
        &mut self,
        source: &ZipSource,
    ) -> Result<(&mut BufferedFileReader<ZipSourceReader>, &mut [u8]), ArchiveError> {
        if self.reader.is_none() {
            let raw = source.open_reader()?;
            self.reader = Some(BufferedFileReader::new(raw, WORKER_READ_BUF_SIZE)?);
        }
        let reader = self.reader.as_mut().expect("reader initialized above");
        Ok((reader, &mut self.staging_buf))
    }
}

struct ExtractContext<'a> {
    source: &'a ZipSource,
    metadata: &'a ZipArchiveMetadata,
    target_dir: &'a Path,
    keep_mtime: bool,
    password: Option<&'a str>,
    cancellation: Option<&'a CancellationToken>,
    progress: &'a SharedProgress,
}

fn check_cancelled(cancellation: Option<&CancellationToken>) -> Result<(), ArchiveError> {
    if let Some(token) = cancellation {
        token.check_cancelled()?;
    }
    Ok(())
}

fn extract_stored_entry(
    ctx: &ExtractContext<'_>,
    desc: &EntryDescriptor,
    state: &mut WorkerState,
    out_file: &mut File,
) -> Result<(), ArchiveError> {
    if desc.size == 0 {
        if desc.crc32 != 0 {
            return Err(ArchiveError::Zip(zip::result::ZipError::InvalidArchive(
                Cow::Owned(format!(
                    "CRC32 mismatch for empty entry '{}': expected {:#010x}, got 0x00000000",
                    desc.enclosed_path.display(),
                    desc.crc32
                )),
            )));
        }
        return Ok(());
    }

    let entry = ctx.metadata.entry(desc.index)?;
    let (reader, staging_buf) = state.split_mut(ctx.source)?;
    let data_start = entry.get_metadata().data_start(reader)?;
    reader.seek(SeekFrom::Start(data_start))?;

    let mut remaining = desc.size;
    let mut hasher = crc32fast::Hasher::new();

    while remaining > 0 {
        check_cancelled(ctx.cancellation)?;

        let want = (remaining as usize).min(staging_buf.len());
        let n = match reader.read(&mut staging_buf[..want]) {
            Ok(0) => {
                return Err(ArchiveError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    format!(
                        "Unexpected EOF while reading stored entry '{}'",
                        desc.enclosed_path.display()
                    ),
                )));
            }
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(ArchiveError::Io(e)),
        };

        let chunk = &staging_buf[..n];
        hasher.update(chunk);
        out_file.write_all(chunk)?;

        remaining -= n as u64;
        ctx.progress
            .add_bytes_and_report_lazy(n as u64, OperationStage::Extracting, || {
                Some(desc.enclosed_path.to_string_lossy().into_owned())
            });
    }

    let computed_crc = hasher.finalize();
    if computed_crc != desc.crc32 {
        return Err(ArchiveError::Zip(zip::result::ZipError::InvalidArchive(
            Cow::Owned(format!(
                "CRC32 mismatch for '{}': expected {:#010x}, got {:#010x}",
                desc.enclosed_path.display(),
                desc.crc32,
                computed_crc
            )),
        )));
    }

    Ok(())
}

fn extract_fallback_entry(
    ctx: &ExtractContext<'_>,
    desc: &EntryDescriptor,
    state: &mut WorkerState,
    out_file: &mut File,
) -> Result<(), ArchiveError> {
    let entry = ctx.metadata.entry(desc.index)?;
    let (reader, staging_buf) = state.split_mut(ctx.source)?;
    let read_opts = ZipReadOptions::new().password(ctx.password.map(str::as_bytes));
    let mut zip_file = match entry.with_reader(reader, read_opts) {
        Ok(zf) => zf,
        Err(zip::result::ZipError::InvalidPassword) => {
            return Err(if ctx.password.is_some() {
                ArchiveError::WrongPassword
            } else {
                ArchiveError::PasswordRequired
            });
        }
        Err(zip::result::ZipError::UnsupportedArchive(msg))
            if msg == zip::result::ZipError::PASSWORD_REQUIRED =>
        {
            return Err(ArchiveError::PasswordRequired);
        }
        Err(e) => return Err(ArchiveError::Zip(e)),
    };

    loop {
        check_cancelled(ctx.cancellation)?;

        let n = match zip_file.read(staging_buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(ArchiveError::Io(e)),
        };

        out_file.write_all(&staging_buf[..n])?;
        ctx.progress
            .add_bytes_and_report_lazy(n as u64, OperationStage::Extracting, || {
                Some(desc.enclosed_path.to_string_lossy().into_owned())
            });
    }

    Ok(())
}

fn read_exact_entry_bytes<R: Read>(
    reader: &mut R,
    buf: &mut [u8],
    entry_path: &Path,
    cancellation: Option<&CancellationToken>,
) -> Result<(), ArchiveError> {
    let mut filled = 0usize;
    while filled < buf.len() {
        check_cancelled(cancellation)?;
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                return Err(ArchiveError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    format!(
                        "Unexpected EOF while reading stored entry '{}'",
                        entry_path.display()
                    ),
                )));
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(ArchiveError::Io(e)),
        }
    }
    Ok(())
}

enum ExtractPipeMsg {
    Data { buf: Vec<u8>, len: usize },
    Eof,
    Err(ArchiveError),
}

fn extract_stored_large_pipelined(
    ctx: &ExtractContext<'_>,
    desc: &EntryDescriptor,
    reader: &mut BufferedFileReader<ZipSourceReader>,
    out_file: &mut File,
) -> Result<(), ArchiveError> {
    let entry = ctx.metadata.entry(desc.index)?;
    let data_start = entry.get_metadata().data_start(reader)?;
    reader.seek(SeekFrom::Start(data_start))?;

    let (empty_tx, empty_rx) = crossbeam_channel::bounded::<Vec<u8>>(2);
    let (full_tx, full_rx) = crossbeam_channel::bounded::<ExtractPipeMsg>(2);
    let _ = empty_tx.send(vec![0u8; LARGE_PIPE_CHUNK_SIZE]);
    let _ = empty_tx.send(vec![0u8; LARGE_PIPE_CHUNK_SIZE]);

    let total_size = desc.size;
    let entry_path = &desc.enclosed_path;
    let cancellation = ctx.cancellation;

    let res = std::thread::scope(|s| -> Result<u32, ArchiveError> {
        let reader_handle = s.spawn(move || {
            let mut remaining = total_size;
            while remaining > 0 {
                let Ok(mut buf) = empty_rx.recv() else {
                    return;
                };
                let want = (remaining as usize).min(buf.len());
                match read_exact_entry_bytes(reader, &mut buf[..want], entry_path, cancellation) {
                    Ok(()) => {
                        remaining -= want as u64;
                        if full_tx.send(ExtractPipeMsg::Data { buf, len: want }).is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        let _ = full_tx.send(ExtractPipeMsg::Err(e));
                        return;
                    }
                }
            }
            let _ = full_tx.send(ExtractPipeMsg::Eof);
        });

        let mut hasher = crc32fast::Hasher::new();
        let write_outcome = (|| -> Result<u32, ArchiveError> {
            loop {
                check_cancelled(cancellation)?;
                match full_rx.recv() {
                    Ok(ExtractPipeMsg::Data { buf, len }) => {
                        let chunk = &buf[..len];
                        hasher.update(chunk);
                        out_file.write_all(chunk)?;
                        ctx.progress.add_bytes_and_report_lazy(
                            len as u64,
                            OperationStage::Extracting,
                            || Some(entry_path.to_string_lossy().into_owned()),
                        );
                        let _ = empty_tx.send(buf);
                    }
                    Ok(ExtractPipeMsg::Eof) => return Ok(hasher.finalize()),
                    Ok(ExtractPipeMsg::Err(e)) => return Err(e),
                    Err(_) => return Err(ArchiveError::Cancelled),
                }
            }
        })();

        drop(full_rx);
        drop(empty_tx);
        let _ = reader_handle.join();
        write_outcome
    });

    let computed_crc = res?;
    if computed_crc != desc.crc32 {
        return Err(ArchiveError::Zip(zip::result::ZipError::InvalidArchive(
            Cow::Owned(format!(
                "CRC32 mismatch for '{}': expected {:#010x}, got {:#010x}",
                desc.enclosed_path.display(),
                desc.crc32,
                computed_crc
            )),
        )));
    }
    Ok(())
}

fn write_preread_stored_entry(
    ctx: &ExtractContext<'_>,
    desc: &EntryDescriptor,
    data: &[u8],
) -> Result<(), ArchiveError> {
    check_cancelled(ctx.cancellation)?;

    let computed_crc = crc32fast::hash(data);
    if computed_crc != desc.crc32 {
        return Err(ArchiveError::Zip(zip::result::ZipError::InvalidArchive(
            Cow::Owned(format!(
                "CRC32 mismatch for '{}': expected {:#010x}, got {:#010x}",
                desc.enclosed_path.display(),
                desc.crc32,
                computed_crc
            )),
        )));
    }

    let base_out_path = ctx.target_dir.join(&desc.enclosed_path);
    let (mut out_file, out_path) = create_collision_safe_file(&base_out_path)?;
    if desc.size >= PREALLOC_THRESHOLD_BYTES {
        preallocate_file(&out_file, desc.size);
    }
    if !data.is_empty()
        && let Err(err) = out_file.write_all(data)
    {
        drop(out_file);
        let _ = std::fs::remove_file(&out_path);
        return Err(ArchiveError::Io(err));
    }
    if ctx.keep_mtime
        && let Some(mtime) = desc.mtime
    {
        let _ = out_file.set_times(FileTimes::new().set_modified(mtime));
    }
    drop(out_file);

    if !data.is_empty() {
        ctx.progress
            .add_bytes_and_report_lazy(data.len() as u64, OperationStage::Extracting, || {
                Some(desc.enclosed_path.to_string_lossy().into_owned())
            });
    }
    ctx.progress
        .inc_files_and_report_lazy(OperationStage::Extracting, || {
            Some(desc.enclosed_path.to_string_lossy().into_owned())
        });
    Ok(())
}

struct StoredWriteJob<'a> {
    desc: &'a EntryDescriptor,
    buf: Option<Vec<u8>>,
    len: usize,
}

fn extract_stored_pipelined(
    ctx: &ExtractContext<'_>,
    file_descriptors: &[EntryDescriptor],
    writer_threads: usize,
    shared_pool: &Mutex<BufferPool>,
) -> Result<(), ArchiveError> {
    let raw = ctx.source.open_reader()?;
    let mut reader = BufferedFileReader::new(raw, WORKER_READ_BUF_SIZE)?;

    let queue_cap = (writer_threads * 4).clamp(8, 64);
    let (tx, rx) = crossbeam_channel::bounded::<StoredWriteJob<'_>>(queue_cap);
    let error_slot: Mutex<Option<ArchiveError>> = Mutex::new(None);
    let in_flight_gate = (Mutex::new(0usize), std::sync::Condvar::new());
    let gate_ref = &in_flight_gate;

    let res = std::thread::scope(|s| -> Result<(), ArchiveError> {
        let mut handles = Vec::with_capacity(writer_threads);
        for _ in 0..writer_threads {
            let rx = rx.clone();
            let err_ref = &error_slot;
            handles.push(s.spawn(move || {
                while let Ok(job) = rx.recv() {
                    let res = match job.buf.as_deref() {
                        Some(slice) => write_preread_stored_entry(ctx, job.desc, &slice[..job.len]),
                        None => write_preread_stored_entry(ctx, job.desc, &[]),
                    };
                    if let Some(buf) = job.buf {
                        let budget = job.len.max(4096);
                        shared_pool
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .release(buf);
                        let (lock, cvar) = gate_ref;
                        let mut used = lock.lock().unwrap_or_else(|e| e.into_inner());
                        *used = used.saturating_sub(budget);
                        cvar.notify_one();
                    }
                    if let Err(e) = res {
                        let mut guard = err_ref.lock().unwrap_or_else(|p| p.into_inner());
                        if guard.is_none() {
                            *guard = Some(e);
                        }
                        let (_, cvar) = gate_ref;
                        cvar.notify_all();
                        break;
                    }
                }
            }));
        }
        drop(rx);

        let reader_res = (|| -> Result<(), ArchiveError> {
            for desc in file_descriptors {
                check_cancelled(ctx.cancellation)?;
                if error_slot.lock().unwrap_or_else(|p| p.into_inner()).is_some() {
                    break;
                }

                if desc.size == 0 {
                    if tx
                        .send(StoredWriteJob {
                            desc,
                            buf: None,
                            len: 0,
                        })
                        .is_err()
                    {
                        break;
                    }
                    continue;
                }

                if desc.size > STREAM_LARGE_THRESHOLD_BYTES {
                    let base_out_path = ctx.target_dir.join(&desc.enclosed_path);
                    let (mut out_file, out_path) = create_collision_safe_file(&base_out_path)?;
                    if desc.size >= PREALLOC_THRESHOLD_BYTES {
                        preallocate_file(&out_file, desc.size);
                    }
                    if let Err(err) =
                        extract_stored_large_pipelined(ctx, desc, &mut reader, &mut out_file)
                    {
                        drop(out_file);
                        let _ = std::fs::remove_file(&out_path);
                        return Err(err);
                    }
                    if ctx.keep_mtime
                        && let Some(mtime) = desc.mtime
                    {
                        let _ = out_file.set_times(FileTimes::new().set_modified(mtime));
                    }
                    drop(out_file);
                    ctx.progress
                        .inc_files_and_report_lazy(OperationStage::Extracting, || {
                            Some(desc.enclosed_path.to_string_lossy().into_owned())
                        });
                    continue;
                }

                let len = desc.size as usize;
                let budget = len.max(4096);
                {
                    let (lock, cvar) = gate_ref;
                    let mut used = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while *used > 0 && *used + budget > MAX_IN_FLIGHT_EXTRACT_BYTES {
                        if error_slot.lock().unwrap_or_else(|p| p.into_inner()).is_some() {
                            break;
                        }
                        if ctx.cancellation.is_some_and(CancellationToken::is_cancelled) {
                            return Err(ArchiveError::Cancelled);
                        }
                        if ctx.cancellation.is_some_and(CancellationToken::is_paused) {
                            // Release the gate lock before blocking on pause so writers can drain.
                            drop(used);
                            check_cancelled(ctx.cancellation)?;
                            used = lock.lock().unwrap_or_else(|e| e.into_inner());
                            continue;
                        }
                        let (next, _) = cvar
                            .wait_timeout(used, Duration::from_millis(20))
                            .unwrap_or_else(|e| e.into_inner());
                        used = next;
                    }
                    *used += budget;
                }

                let mut buf = shared_pool
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .acquire(len);
                let entry = ctx.metadata.entry(desc.index)?;
                let data_start = match entry.get_metadata().data_start(&mut reader) {
                    Ok(pos) => pos,
                    Err(e) => {
                        shared_pool
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .release(buf);
                        let (lock, cvar) = gate_ref;
                        let mut used = lock.lock().unwrap_or_else(|e| e.into_inner());
                        *used = used.saturating_sub(budget);
                        cvar.notify_one();
                        return Err(e.into());
                    }
                };
                if let Err(e) = reader.seek(SeekFrom::Start(data_start)) {
                    shared_pool
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .release(buf);
                    let (lock, cvar) = gate_ref;
                    let mut used = lock.lock().unwrap_or_else(|e| e.into_inner());
                    *used = used.saturating_sub(budget);
                    cvar.notify_one();
                    return Err(ArchiveError::Io(e));
                }
                if let Err(e) =
                    read_exact_entry_bytes(&mut reader, &mut buf[..len], &desc.enclosed_path, ctx.cancellation)
                {
                    shared_pool
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .release(buf);
                    let (lock, cvar) = gate_ref;
                    let mut used = lock.lock().unwrap_or_else(|e| e.into_inner());
                    *used = used.saturating_sub(budget);
                    cvar.notify_one();
                    return Err(e);
                }

                if tx
                    .send(StoredWriteJob {
                        desc,
                        buf: Some(buf),
                        len,
                    })
                    .is_err()
                {
                    let (lock, cvar) = gate_ref;
                    let mut used = lock.lock().unwrap_or_else(|e| e.into_inner());
                    *used = used.saturating_sub(budget);
                    cvar.notify_one();
                    break;
                }
            }
            Ok(())
        })();

        drop(tx);
        for h in handles {
            let _ = h.join();
        }
        reader_res
    });

    if let Some(e) = error_slot.into_inner().unwrap_or_else(|p| p.into_inner()) {
        return Err(e);
    }
    res
}

fn extract_one_file(
    ctx: &ExtractContext<'_>,
    desc: &EntryDescriptor,
    state: &mut WorkerState,
) -> Result<(), ArchiveError> {
    check_cancelled(ctx.cancellation)?;

    let base_out_path = ctx.target_dir.join(&desc.enclosed_path);
    let (mut out_file, out_path) = create_collision_safe_file(&base_out_path)?;

    if desc.size >= PREALLOC_THRESHOLD_BYTES {
        preallocate_file(&out_file, desc.size);
    }

    let use_stored_fast_path = !desc.is_encrypted
        && desc.compression_method == CompressionMethod::Stored
        && desc.compressed_size == desc.size;

    let write_res = if use_stored_fast_path {
        if desc.size > STREAM_LARGE_THRESHOLD_BYTES {
            let (reader, _) = state.split_mut(ctx.source)?;
            extract_stored_large_pipelined(ctx, desc, reader, &mut out_file)
        } else {
            extract_stored_entry(ctx, desc, state, &mut out_file)
        }
    } else {
        extract_fallback_entry(ctx, desc, state, &mut out_file)
    };

    if let Err(err) = write_res {
        drop(out_file);
        let _ = std::fs::remove_file(&out_path);
        return Err(err);
    }

    if ctx.keep_mtime
        && let Some(mtime) = desc.mtime
    {
        let _ = out_file.set_times(FileTimes::new().set_modified(mtime));
    }

    drop(out_file);

    ctx.progress
        .inc_files_and_report_lazy(OperationStage::Extracting, || {
            Some(desc.enclosed_path.to_string_lossy().into_owned())
        });

    Ok(())
}

/// Extracts a `.zip`, `.osz`, `.osk`, `.qp`, or `.qs` archive.
pub fn extract_archive(
    archive_path: &Path,
    options: &UnzipOptions,
    cancellation: Option<&CancellationToken>,
    progress_tx: Option<crossbeam_channel::Sender<ProgressUpdate>>,
) -> Result<ExtractResult, ArchiveError> {
    extract_archive_with_id(archive_path, options, cancellation, progress_tx, None)
}

/// Extracts a `.zip`, `.osz`, `.osk`, `.qp`, or `.qs` archive with an optional caller-supplied `operation_id`.
pub fn extract_archive_with_id(
    archive_path: &Path,
    options: &UnzipOptions,
    cancellation: Option<&CancellationToken>,
    progress_tx: Option<crossbeam_channel::Sender<ProgressUpdate>>,
    operation_id: Option<&str>,
) -> Result<ExtractResult, ArchiveError> {
    let local_pool = Mutex::new(BufferPool::new());
    extract_archive_with_resources(
        archive_path,
        options,
        cancellation,
        progress_tx,
        operation_id,
        &local_pool,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn extract_archive_with_resources(
    archive_path: &Path,
    options: &UnzipOptions,
    cancellation: Option<&CancellationToken>,
    progress_tx: Option<crossbeam_channel::Sender<ProgressUpdate>>,
    operation_id: Option<&str>,
    shared_pool: &Mutex<BufferPool>,
    shared_rayon: Option<&rayon::ThreadPool>,
) -> Result<ExtractResult, ArchiveError> {
    let start_time = Instant::now();
    let archive_path = normalize_extended_path(archive_path);

    if let Some(token) = cancellation {
        token.check_cancelled()?;
    }

    let resolved = crate::multipart::resolve_archive(&archive_path)?;
    let (zip_source, volumes_to_delete, archive_stem, base_anchor) = match resolved.kind {
        Some(VolumeKind::ByteSplit) => {
            let Some(fmt) = resolved.inner_format else {
                return Err(ArchiveError::Other(format!(
                    "Unsupported split archive format for '{}'",
                    strip_extended_prefix(&archive_path).display()
                )));
            };
            if !fmt.is_zip() {
                return crate::multi_extract::extract_non_zip_resolved(
                    &resolved,
                    fmt,
                    options,
                    cancellation,
                    progress_tx,
                    operation_id,
                );
            }
            let multi = MultiVolumeReader::from_paths(&resolved.volumes)?;
            (
                ZipSource::Multi(multi),
                resolved.volumes,
                resolved.display_stem,
                resolved.entry_path,
            )
        }
        Some(VolumeKind::RarPart | VolumeKind::RarOld) => {
            return crate::multi_extract::extract_non_zip_resolved(
                &resolved,
                crate::multi_extract::ArchiveFormat::Rar,
                options,
                cancellation,
                progress_tx,
                operation_id,
            );
        }
        Some(VolumeKind::SplitZip) => {
            let Some(prepared) = crate::multipart::prepare_split_zip(&resolved.entry_path)? else {
                return Err(ArchiveError::Other(format!(
                    "'{}' is not a multi-volume ZIP matching '{}'",
                    strip_extended_prefix(&resolved.entry_path).display(),
                    strip_extended_prefix(&archive_path).display()
                )));
            };
            (
                ZipSource::Multi(prepared.to_reader()),
                prepared.volumes,
                resolved.display_stem,
                resolved.entry_path,
            )
        }
        None => {
            if let Some(fmt) = resolved.inner_format
                && !fmt.is_zip()
            {
                return crate::multi_extract::extract_non_zip_resolved(
                    &resolved,
                    fmt,
                    options,
                    cancellation,
                    progress_tx,
                    operation_id,
                );
            }
            if let Some(prepared) = crate::multipart::prepare_split_zip(&resolved.entry_path)? {
                (
                    ZipSource::Multi(prepared.to_reader()),
                    prepared.volumes,
                    resolved.display_stem,
                    resolved.entry_path,
                )
            } else {
                (
                    ZipSource::Single(resolved.entry_path.clone()),
                    resolved.volumes,
                    resolved.display_stem,
                    resolved.entry_path,
                )
            }
        }
    };

    let zip_reader = zip_source.open_reader()?;
    let zip = ZipArchive::new(BufferedFileReader::new(zip_reader, WORKER_READ_BUF_SIZE)?)?;

    let raw_base_dir = match &options.destination_dir {
        Some(dir) => dir.clone(),
        None => base_anchor
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".")),
    };
    let base_dir = normalize_output_path(&raw_base_dir);

    let target_dir = if options.keep_top_dir {
        base_dir.join(&archive_stem)
    } else {
        base_dir.clone()
    };

    let mut total_bytes = 0u64;
    let mut total_files = 0usize;
    let mut descriptors = Vec::with_capacity(zip.len());
    let keep_mtime = options.keep_mtime;

    for i in 0..zip.len() {
        if let Some(token) = cancellation {
            token.check_cancelled()?;
        }

        let entry = zip.by_index_data(i)?;
        let name = match entry.name() {
            Ok(n) => n.into_owned(),
            Err(_) => String::from_utf8_lossy(entry.name_raw()).into_owned(),
        };
        let is_dir = entry.is_dir();
        let size = entry.size();

        let enclosed_path = match entry.enclosed_name() {
            Some(p) => p,
            None => {
                return Err(ArchiveError::ZipSlipDetected(name));
            }
        };

        if !is_safe_entry_path(&enclosed_path, is_dir) {
            return Err(ArchiveError::ZipSlipDetected(name));
        }

        let mtime = if keep_mtime && !is_dir {
            entry.last_modified().and_then(zip_datetime_to_system_time)
        } else {
            None
        };

        if !is_dir {
            total_bytes += size;
            total_files += 1;
        }

        descriptors.push(EntryDescriptor {
            index: i,
            enclosed_path,
            is_dir,
            size,
            compressed_size: entry.compressed_size(),
            header_start: entry.header_start(),
            crc32: entry.crc32(),
            compression_method: entry.compression(),
            is_encrypted: entry.encrypted(),
            mtime,
        });
    }

    let has_password = options.password.as_ref().is_some_and(|p| !p.is_empty());
    if !has_password && descriptors.iter().any(|d| !d.is_dir && d.is_encrypted) {
        return Err(ArchiveError::PasswordRequired);
    }

    let metadata: Arc<ZipArchiveMetadata> = zip.metadata();
    // Drop the scan handle before extraction / optional deletion.
    drop(zip);

    let leaf_dirs = collect_leaf_dirs(&descriptors);
    std::fs::create_dir_all(&base_dir)?;
    if options.keep_top_dir {
        match std::fs::create_dir(&target_dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if is_reparse_or_symlink(&target_dir)? {
                    return Err(ArchiveError::ZipSlipDetected(archive_stem));
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    if !leaf_dirs.is_empty() {
        ensure_safe_dir_tree(&target_dir, &leaf_dirs)?;
    }

    let op_id = operation_id
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("unzip-{}", fastrand::u64(..)));
    let progress = SharedProgress::new(
        op_id,
        archive_stem,
        total_bytes,
        total_files,
        progress_tx,
    );

    progress.send_immediate(OperationStage::Extracting, None);

    let mut file_descriptors: Vec<_> = descriptors.into_iter().filter(|d| !d.is_dir).collect();
    file_descriptors.sort_unstable_by_key(|d| d.header_start);

    if !file_descriptors.is_empty() {
        let ctx = ExtractContext {
            source: &zip_source,
            metadata: &metadata,
            target_dir: &target_dir,
            keep_mtime,
            password: options.password.as_deref(),
            cancellation,
            progress: &progress,
        };
        let single_threaded = options.max_threads == Some(1) || file_descriptors.len() == 1;
        let all_stored = file_descriptors.iter().all(|d| {
            !d.is_encrypted
                && d.compression_method == CompressionMethod::Stored
                && d.compressed_size == d.size
        });
        if single_threaded {
            let mut state = WorkerState::new();
            for desc in &file_descriptors {
                extract_one_file(&ctx, desc, &mut state)?;
            }
        } else if all_stored {
            let desired_threads = match options.max_threads {
                Some(n) if n > 1 => n,
                _ => std::thread::available_parallelism()
                    .map(|n| n.get().min(8))
                    .unwrap_or(4),
            };
            let writer_threads = desired_threads.min(file_descriptors.len()).max(1);
            extract_stored_pipelined(&ctx, &file_descriptors, writer_threads, shared_pool)?;
        } else {
            let desired_threads = match options.max_threads {
                Some(n) if n > 1 => n,
                _ => std::thread::available_parallelism()
                    .map(|n| n.get().min(8))
                    .unwrap_or(4),
            };
            let thread_count = desired_threads.min(file_descriptors.len()).max(1);
            let run_parallel = || {
                file_descriptors
                    .par_iter()
                    .try_for_each_init(WorkerState::new, |state, desc| {
                        extract_one_file(&ctx, desc, state)
                    })
            };
            if let Some(pool) = shared_rayon {
                pool.install(run_parallel)?;
            } else {
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(thread_count)
                    .build()
                    .map_err(|e| ArchiveError::Other(format!("Failed to build extraction pool: {e}")))?;
                pool.install(run_parallel)?;
            }
        }
    }

    let final_bytes = progress.bytes_processed();
    let final_files = progress.files_processed();

    let warnings = if options.delete_original {
        progress.send_immediate(OperationStage::CleaningUp, None);
        crate::multipart::delete_volumes(&volumes_to_delete)
    } else {
        Vec::new()
    };

    progress.send_immediate(OperationStage::Completed, None);

    Ok(ExtractResult {
        output_dir: strip_extended_prefix(&target_dir),
        bytes_extracted: final_bytes,
        files_extracted: final_files,
        total_files,
        elapsed: start_time.elapsed(),
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zip::{create_archive, ZipOptions};
    use tempfile::tempdir;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    #[test]
    fn test_extract_archive_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let src_folder = dir.path().join("FolderToZip");
        std::fs::create_dir(&src_folder)?;
        std::fs::write(src_folder.join("data.txt"), b"Uncompressed file data")?;

        let zip_opts = ZipOptions::default();
        let zip_res = create_archive(&[src_folder], Some("ArchiveToExtract"), &zip_opts, None, None)?;

        let dest_extract = dir.path().join("ExtractedOutput");
        let unzip_opts = UnzipOptions {
            keep_top_dir: false,
            destination_dir: Some(dest_extract.clone()),
            ..Default::default()
        };

        let extract_res = extract_archive(&zip_res.output_path, &unzip_opts, None, None)?;
        assert_eq!(extract_res.files_extracted, 1);

        let extracted_file = dest_extract.join("data.txt");
        assert!(extracted_file.exists());
        let content = std::fs::read(&extracted_file)?;
        assert_eq!(content, b"Uncompressed file data");
        Ok(())
    }

    #[test]
    fn test_parallel_stored_extraction() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let zip_path = dir.path().join("stored_parallel.zip");

        let large_payload: Vec<u8> = (0..(128 * 1024)).map(|i| (i % 251) as u8).collect();
        let mut expected = Vec::new();

        {
            let file = File::create(&zip_path)?;
            let mut writer = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

            writer.start_file("empty.txt", opts)?;
            expected.push(("empty.txt".to_string(), Vec::new()));

            writer.start_file("large.bin", opts)?;
            writer.write_all(&large_payload)?;
            expected.push(("large.bin".to_string(), large_payload.clone()));

            for i in 0..24 {
                let name = format!("nested/dir_{}/file_{}.txt", i % 4, i);
                let data = format!("stored payload #{i}").into_bytes();
                writer.start_file(&name, opts)?;
                writer.write_all(&data)?;
                expected.push((name, data));
            }
            writer.finish()?;
        }

        let (inspected_bytes, inspected_files) = inspect_zip(&zip_path)?;
        assert_eq!(inspected_files, expected.len());
        let expected_total_bytes: u64 = expected.iter().map(|(_, d)| d.len() as u64).sum();
        assert_eq!(inspected_bytes, expected_total_bytes);

        let dest_dir = dir.path().join("out");
        let unzip_opts = UnzipOptions {
            keep_top_dir: false,
            destination_dir: Some(dest_dir.clone()),
            max_threads: Some(4),
            ..Default::default()
        };

        let res = extract_archive_with_id(&zip_path, &unzip_opts, None, None, Some("op-stored"))?;
        assert_eq!(res.files_extracted, expected.len());
        assert_eq!(res.total_files, expected.len());
        assert_eq!(res.bytes_extracted, expected_total_bytes);

        for (rel, data) in expected {
            let extracted = std::fs::read(dest_dir.join(rel))?;
            assert_eq!(extracted, data);
        }
        Ok(())
    }

    #[test]
    fn test_parallel_deflate_extraction_with_keep_mtime() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let zip_path = dir.path().join("deflate_mtime.zip");
        let zip_dt = DateTime::from_date_and_time(2023, 7, 14, 15, 30, 20)?;
        let expected_sys_time = zip_datetime_to_system_time(zip_dt).expect("valid datetime");

        let mut expected = Vec::new();
        {
            let file = File::create(&zip_path)?;
            let mut writer = ZipWriter::new(file);
            let opts = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .last_modified_time(zip_dt);

            for i in 0..16 {
                let name = format!("sub/compressed_{i}.txt");
                let data = format!("highly compressible repeated text #{i} ").repeat(200).into_bytes();
                writer.start_file(&name, opts)?;
                writer.write_all(&data)?;
                expected.push((name, data));
            }
            writer.finish()?;
        }

        let dest_dir = dir.path().join("out_deflate");
        let unzip_opts = UnzipOptions {
            keep_top_dir: false,
            destination_dir: Some(dest_dir.clone()),
            keep_mtime: true,
            max_threads: Some(4),
            ..Default::default()
        };

        let res = extract_archive(&zip_path, &unzip_opts, None, None)?;
        assert_eq!(res.files_extracted, expected.len());

        for (rel, data) in expected {
            let out_path = dest_dir.join(rel);
            assert_eq!(std::fs::read(&out_path)?, data);
            let modified = std::fs::metadata(&out_path)?.modified()?;
            let diff = if modified >= expected_sys_time {
                modified.duration_since(expected_sys_time)?
            } else {
                expected_sys_time.duration_since(modified)?
            };
            assert!(
                diff <= Duration::from_secs(2),
                "Expected mtime within 2s MS-DOS precision, got diff {:?}",
                diff
            );
        }
        Ok(())
    }

    #[test]
    fn test_concurrent_collision_handling() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let zip_path = dir.path().join("collisions.zip");

        let variants = [
            ("dup.txt", b"payload-0".as_slice()),
            ("./dup.txt", b"payload-1".as_slice()),
            ("a/../dup.txt", b"payload-2".as_slice()),
            ("././dup.txt", b"payload-3".as_slice()),
        ];

        {
            let file = File::create(&zip_path)?;
            let mut writer = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for (name, data) in variants {
                writer.start_file(name, opts)?;
                writer.write_all(data)?;
            }
            writer.finish()?;
        }

        let dest_dir = dir.path().join("collision_out");
        std::fs::create_dir(&dest_dir)?;
        std::fs::write(dest_dir.join("dup.txt"), b"pre-existing")?;

        let unzip_opts = UnzipOptions {
            keep_top_dir: false,
            destination_dir: Some(dest_dir.clone()),
            max_threads: Some(4),
            ..Default::default()
        };

        let res = extract_archive(&zip_path, &unzip_opts, None, None)?;
        assert_eq!(res.files_extracted, 4);

        let mut contents: Vec<Vec<u8>> = Vec::new();
        for name in [
            "dup.txt",
            "dup (1).txt",
            "dup (2).txt",
            "dup (3).txt",
            "dup (4).txt",
        ] {
            let p = dest_dir.join(name);
            assert!(p.exists(), "Expected collision-safe file {:?} to exist", p);
            contents.push(std::fs::read(p)?);
        }

        for expected_data in [
            b"pre-existing".as_slice(),
            b"payload-0".as_slice(),
            b"payload-1".as_slice(),
            b"payload-2".as_slice(),
            b"payload-3".as_slice(),
        ] {
            assert!(
                contents.iter().any(|c| c.as_slice() == expected_data),
                "Missing payload {:?}",
                String::from_utf8_lossy(expected_data)
            );
        }

        Ok(())
    }

    #[test]
    fn test_stored_crc32_mismatch_detected() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let zip_path = dir.path().join("corrupt.zip");
        let marker = b"UNIQUE_STORED_PAYLOAD_TO_CORRUPT";

        {
            let file = File::create(&zip_path)?;
            let mut writer = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            writer.start_file("corrupt.bin", opts)?;
            writer.write_all(marker)?;
            writer.finish()?;
        }

        // Flip one byte inside the stored payload without altering headers.
        let mut raw = std::fs::read(&zip_path)?;
        let pos = raw
            .windows(marker.len())
            .position(|w| w == marker)
            .expect("marker present in stored zip");
        raw[pos] ^= 0xFF;
        std::fs::write(&zip_path, &raw)?;

        let dest_dir = dir.path().join("corrupt_out");
        let unzip_opts = UnzipOptions {
            keep_top_dir: false,
            destination_dir: Some(dest_dir.clone()),
            max_threads: Some(2),
            ..Default::default()
        };

        let err = extract_archive(&zip_path, &unzip_opts, None, None).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("CRC32 mismatch"),
            "Expected CRC32 mismatch error, got: {msg}"
        );
        assert!(
            !dest_dir.join("corrupt.bin").exists(),
            "Corrupted partial file should be cleaned up"
        );
        Ok(())
    }

    #[test]
    fn test_mid_stream_cancellation() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let zip_path = dir.path().join("cancel.zip");

        let chunk = vec![0xABu8; 512 * 1024];
        {
            let file = File::create(&zip_path)?;
            let mut writer = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for i in 0..40 {
                writer.start_file(format!("part_{i:02}.bin"), opts)?;
                writer.write_all(&chunk)?;
            }
            writer.finish()?;
        }

        let dest_dir = dir.path().join("cancel_out");
        let unzip_opts = UnzipOptions {
            keep_top_dir: false,
            destination_dir: Some(dest_dir),
            max_threads: Some(1),
            ..Default::default()
        };

        let token = CancellationToken::new();
        let token_clone = token.clone();
        let (tx, rx) = crossbeam_channel::unbounded();

        let zip_path_clone = zip_path.clone();
        let handle = std::thread::spawn(move || {
            extract_archive(&zip_path_clone, &unzip_opts, Some(&token_clone), Some(tx))
        });

        // Wait for extraction to start, then cancel while streaming chunks/entries.
        for update in rx {
            if update.stage == OperationStage::Extracting
                && (update.bytes_processed > 0 || update.files_processed > 0)
            {
                token.cancel();
                break;
            }
            if update.stage == OperationStage::Extracting {
                // Fallback if all updates complete within first 40ms window: cancel immediately
                // after the initial Extracting event plus a tiny yield.
                std::thread::sleep(Duration::from_millis(2));
                token.cancel();
                break;
            }
        }

        let res = handle.join().expect("extract thread panicked");
        assert!(
            matches!(res, Err(ArchiveError::Cancelled)),
            "Expected Err(ArchiveError::Cancelled), got {:?}",
            res
        );
        Ok(())
    }
}
