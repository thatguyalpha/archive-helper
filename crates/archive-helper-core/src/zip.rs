use crate::atomic::AtomicFileWriter;
use crate::error::{ArchiveError, ArchiveWarning};
use crate::fs::{
    clean_path_components, is_same_or_child_path, normalize_extended_path, normalize_output_path,
    open_resilient_read, safe_delete_dir_all, safe_delete_file, strip_extended_prefix,
    validate_archive_name,
};
use crate::progress::{CancellationToken, OperationStage, ProgressReporter, ProgressUpdate};
use crate::scanner::{scan_sources, ArchiveExtension, DiscoveredEntry, PreScanResult};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zip::DateTime;

const SMALL_FILE_THRESHOLD: u64 = 16 * 1024 * 1024; // 16 MiB
const SMALL_BUF_BUCKET_LIMIT: usize = 128 * 1024; // 128 KiB
const MAX_SMALL_POOL_BUFFERS: usize = 128; // up to 16 MiB
const MAX_MEDIUM_POOL_BUFFERS: usize = 32; // up to ~192 MiB peak across batch
const MAX_IN_FLIGHT_BYTES: usize = 128 * 1024 * 1024; // 128 MiB
const ZIP64_U32_SENTINEL: u32 = 0xFFFF_FFFF;
const ZIP64_U16_SENTINEL: u16 = 0xFFFF;
const ZIP_FLAG_UTF8: u16 = 0x0800;
const DEFAULT_DOS_TIME: u16 = 0x0000;
const DEFAULT_DOS_DATE: u16 = 0x0021; // 1980-01-01

/// Configuration options for zip archive creation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ZipOptions {
    /// Whether to delete original source files/folders after successful archive creation.
    pub delete_original: bool,
    /// Automatically predict archive extension (.osz/.qp for beatmaps, .osk/.qs for skins, .zip otherwise).
    pub predict_ext: bool,
    /// Preserve the latest modification timestamp from source entries onto the archive and its entries.
    pub keep_mtime: bool,
    /// Custom destination directory (defaults to the common ancestor directory of sources).
    pub destination_dir: Option<PathBuf>,
    /// Stream read/write buffer capacity in bytes (default: 4 MiB).
    pub buffer_size: usize,
    /// Number of worker threads for parallel read/hashing (None = auto-detect).
    #[serde(default)]
    pub max_threads: Option<usize>,
}

impl Default for ZipOptions {
    fn default() -> Self {
        Self {
            delete_original: false,
            predict_ext: true,
            keep_mtime: true,
            destination_dir: None,
            buffer_size: AtomicFileWriter::DEFAULT_BUFFER_SIZE, // 4 MiB
            max_threads: None,
        }
    }
}

/// Result summary of an archive creation operation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ArchiveResult {
    /// Absolute path to the created archive
    pub output_path: PathBuf,
    /// Total bytes written to the archive
    pub bytes_written: u64,
    /// Total regular files successfully written
    pub files_archived: usize,
    /// Total regular files discovered during pre-scan
    pub total_files: usize,
    /// Wall-clock time taken for the entire operation
    pub elapsed: Duration,
    /// Non-fatal warnings encountered (e.g. skipped locked files, failed deletions)
    pub warnings: Vec<ArchiveWarning>,
}

#[inline]
fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

/// Converts Unix seconds (UTC) into `(year, month, day, hour, minute, second)` using
/// Howard Hinnant's civil-from-days algorithm without heap allocations or `OffsetDateTime` overhead.
#[inline]
fn unix_secs_to_calendar(secs: i64) -> (i64, u8, u8, u8, u8, u8) {
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400) as u32;
    let hour = (tod / 3_600) as u8;
    let minute = ((tod % 3_600) / 60) as u8;
    let second = (tod % 60) as u8;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u32;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    if m <= 2 {
        y += 1;
    }
    (y, m, d, hour, minute, second)
}

#[inline]
fn clamp_dos_calendar(secs: i64) -> (u16, u8, u8, u8, u8, u8) {
    let (mut year, month, mut day, hour, minute, second) = unix_secs_to_calendar(secs);
    year = year.clamp(1980, 2107);
    if month == 2 && day == 29 && !is_leap_year(year) {
        day = 28;
    }
    (year as u16, month, day, hour, minute, second)
}

#[inline]
fn system_time_to_unix_secs(st: SystemTime) -> i64 {
    match st.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => {
            let d = e.duration();
            let secs = d.as_secs() as i64;
            if d.subsec_nanos() > 0 {
                -secs - 1
            } else {
                -secs
            }
        }
    }
}

#[inline]
fn unix_secs_to_dos_datetime(secs: i64) -> (u16, u16) {
    let (year, month, day, hour, minute, second) = clamp_dos_calendar(secs);
    let dos_time = ((hour as u16) << 11) | ((minute as u16) << 5) | ((second as u16) >> 1);
    let dos_date = ((year - 1980) << 9) | ((month as u16) << 5) | (day as u16);
    (dos_time, dos_date)
}

/// Converts a `SystemTime` to a `zip::DateTime` clamped to the valid MS-DOS timestamp range (1980..2107).
pub fn system_time_to_zip_datetime(st: SystemTime) -> Option<DateTime> {
    let secs = system_time_to_unix_secs(st);
    let (year, month, day, hour, minute, second) = clamp_dos_calendar(secs);
    DateTime::from_date_and_time(year, month, day, hour, minute, second).ok()
}

/// 1-entry 2-second bucket cache for MS-DOS timestamp conversion across tens of thousands of entries.
struct DosDateTimeCache {
    last_bucket: i64,
    last_time: u16,
    last_date: u16,
}

impl DosDateTimeCache {
    fn new() -> Self {
        Self {
            last_bucket: i64::MIN,
            last_time: DEFAULT_DOS_TIME,
            last_date: DEFAULT_DOS_DATE,
        }
    }

    #[inline]
    fn get_or_default(&mut self, modified: Option<SystemTime>, keep_mtime: bool) -> (u16, u16) {
        if !keep_mtime {
            return (DEFAULT_DOS_TIME, DEFAULT_DOS_DATE);
        }
        let Some(st) = modified else {
            return (DEFAULT_DOS_TIME, DEFAULT_DOS_DATE);
        };
        let secs = system_time_to_unix_secs(st);
        let bucket = secs >> 1;
        if bucket == self.last_bucket {
            return (self.last_time, self.last_date);
        }
        let (dos_time, dos_date) = unix_secs_to_dos_datetime(secs);
        self.last_bucket = bucket;
        self.last_time = dos_time;
        self.last_date = dos_date;
        (dos_time, dos_date)
    }
}

struct PreNormalizedRoot {
    raw_prefix: PathBuf,
    extended_prefix: PathBuf,
}

fn build_normalized_roots(sources: &[PathBuf]) -> Vec<PreNormalizedRoot> {
    let mut roots = Vec::with_capacity(sources.len() * 2);
    for src in sources {
        let extended = normalize_extended_path(src);
        roots.push(PreNormalizedRoot {
            raw_prefix: src.clone(),
            extended_prefix: extended.clone(),
        });
        let cleaned = clean_path_components(src);
        if cleaned != *src {
            roots.push(PreNormalizedRoot {
                raw_prefix: cleaned,
                extended_prefix: extended,
            });
        }
    }
    roots
}

#[inline]
fn is_extended_path(path: &Path) -> bool {
    #[cfg(windows)]
    {
        let b = path.as_os_str().as_encoded_bytes();
        b.starts_with(br"\\?\") || b.starts_with(br"\\.\")
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

fn try_apply_normalized_root(path: &Path, roots: &[PreNormalizedRoot]) -> Option<PathBuf> {
    for root in roots {
        if let Ok(rel) = path.strip_prefix(&root.raw_prefix) {
            if rel.as_os_str().is_empty() {
                return Some(root.extended_prefix.clone());
            }
            let has_dot = rel
                .components()
                .any(|c| matches!(c, Component::CurDir | Component::ParentDir));
            if !has_dot {
                return Some(root.extended_prefix.join(rel));
            }
        }
    }
    None
}

fn open_entry_read(path: &Path, roots: &[PreNormalizedRoot]) -> io::Result<File> {
    if is_extended_path(path) {
        return open_resilient_with_normalized(path);
    }
    if let Some(ext) = try_apply_normalized_root(path, roots) {
        return open_resilient_with_normalized(&ext);
    }
    open_resilient_read(path)
}

fn open_resilient_with_normalized(normalized_path: &Path) -> io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_SEQUENTIAL_SCAN, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
        options.custom_flags(FILE_FLAG_SEQUENTIAL_SCAN);
    }

    options.open(normalized_path)
}

struct StreamedEntryState {
    header_start: u64,
    name_len: u16,
    dos_time: u16,
    dos_date: u16,
    zip64_lfh: bool,
}

struct LfhPatch {
    header_start: u64,
    patch12: [u8; 12],
    zip64_patch: Option<(u64, [u8; 16])>,
}

/// High-speed Stored (method 0) ZIP32 & ZIP64 writer.
///
/// Writes Local File Headers without Data Descriptors for pre-read files, defers LFH patching
/// for streamed large files until `finish()` (avoiding mid-stream `BufWriter::seek` flushes),
/// and accumulates Central Directory records in a single contiguous byte buffer.
struct StoredZipWriter {
    writer: AtomicFileWriter,
    current_offset: u64,
    cd_buffer: Vec<u8>,
    pending_patches: Vec<LfhPatch>,
    entry_count: u64,
    needs_zip64: bool,
    any_rollback: bool,
}

impl StoredZipWriter {
    fn new(writer: AtomicFileWriter, estimated_entries: usize) -> Self {
        Self {
            writer,
            current_offset: 0,
            cd_buffer: Vec::with_capacity(estimated_entries.saturating_mul(80).min(16 * 1024 * 1024)),
            pending_patches: Vec::new(),
            entry_count: 0,
            needs_zip64: false,
            any_rollback: false,
        }
    }

    fn write_lfh(
        &mut self,
        name_bytes: &[u8],
        crc32: u32,
        size: u64,
        dos_time: u16,
        dos_date: u16,
        force_zip64_extra: bool,
    ) -> io::Result<()> {
        let name_len = u16::try_from(name_bytes.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "Archive entry name exceeds 65535 bytes")
        })?;
        let use_zip64 = force_zip64_extra || size >= ZIP64_U32_SENTINEL as u64;
        let version_needed: u16 = if use_zip64 { 45 } else { 20 };
        let (comp32, uncomp32, extra_len): (u32, u32, u16) = if use_zip64 {
            (ZIP64_U32_SENTINEL, ZIP64_U32_SENTINEL, 20)
        } else {
            (size as u32, size as u32, 0)
        };

        let mut lfh = [0u8; 30];
        lfh[0..4].copy_from_slice(&0x0403_4b50u32.to_le_bytes());
        lfh[4..6].copy_from_slice(&version_needed.to_le_bytes());
        lfh[6..8].copy_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
        // lfh[8..10] compression method = 0 (Stored)
        lfh[10..12].copy_from_slice(&dos_time.to_le_bytes());
        lfh[12..14].copy_from_slice(&dos_date.to_le_bytes());
        lfh[14..18].copy_from_slice(&crc32.to_le_bytes());
        lfh[18..22].copy_from_slice(&comp32.to_le_bytes());
        lfh[22..26].copy_from_slice(&uncomp32.to_le_bytes());
        lfh[26..28].copy_from_slice(&name_len.to_le_bytes());
        lfh[28..30].copy_from_slice(&extra_len.to_le_bytes());

        let total_len = 30 + name_bytes.len() + extra_len as usize;
        if total_len <= 512 {
            let mut combined = [0u8; 512];
            combined[..30].copy_from_slice(&lfh);
            combined[30..30 + name_bytes.len()].copy_from_slice(name_bytes);
            if use_zip64 {
                let off = 30 + name_bytes.len();
                combined[off..off + 2].copy_from_slice(&0x0001u16.to_le_bytes());
                combined[off + 2..off + 4].copy_from_slice(&16u16.to_le_bytes());
                combined[off + 4..off + 12].copy_from_slice(&size.to_le_bytes());
                combined[off + 12..off + 20].copy_from_slice(&size.to_le_bytes());
            }
            self.writer.write_all(&combined[..total_len])?;
        } else {
            self.writer.write_all(&lfh)?;
            self.writer.write_all(name_bytes)?;
            if use_zip64 {
                let mut extra = [0u8; 20];
                extra[0..2].copy_from_slice(&0x0001u16.to_le_bytes());
                extra[2..4].copy_from_slice(&16u16.to_le_bytes());
                extra[4..12].copy_from_slice(&size.to_le_bytes());
                extra[12..20].copy_from_slice(&size.to_le_bytes());
                self.writer.write_all(&extra)?;
            }
        }

        self.current_offset += total_len as u64;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn push_cdfh(
        &mut self,
        name_bytes: &[u8],
        crc32: u32,
        size: u64,
        header_start: u64,
        dos_time: u16,
        dos_date: u16,
        is_dir: bool,
    ) -> io::Result<()> {
        let name_len = u16::try_from(name_bytes.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "Archive entry name exceeds 65535 bytes")
        })?;
        let needs_zip64_sizes = size >= ZIP64_U32_SENTINEL as u64;
        let needs_zip64_offset = header_start >= ZIP64_U32_SENTINEL as u64;

        let extra_data_len: u16 =
            (if needs_zip64_sizes { 16 } else { 0 }) + (if needs_zip64_offset { 8 } else { 0 });
        let extra_len: u16 = if extra_data_len > 0 { 4 + extra_data_len } else { 0 };
        if extra_len > 0 {
            self.needs_zip64 = true;
        }

        let version_needed: u16 = if extra_len > 0 { 45 } else { 20 };
        // System = DOS (0) in high byte
        let version_made_by: u16 = version_needed;
        let external_attrs: u32 = if is_dir { 0x10 } else { 0 };

        let comp32 = if needs_zip64_sizes { ZIP64_U32_SENTINEL } else { size as u32 };
        let uncomp32 = if needs_zip64_sizes { ZIP64_U32_SENTINEL } else { size as u32 };
        let offset32 = if needs_zip64_offset { ZIP64_U32_SENTINEL } else { header_start as u32 };

        let mut cdfh = [0u8; 46];
        cdfh[0..4].copy_from_slice(&0x0201_4b50u32.to_le_bytes());
        cdfh[4..6].copy_from_slice(&version_made_by.to_le_bytes());
        cdfh[6..8].copy_from_slice(&version_needed.to_le_bytes());
        cdfh[8..10].copy_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
        // cdfh[10..12] compression method = 0 (Stored)
        cdfh[12..14].copy_from_slice(&dos_time.to_le_bytes());
        cdfh[14..16].copy_from_slice(&dos_date.to_le_bytes());
        cdfh[16..20].copy_from_slice(&crc32.to_le_bytes());
        cdfh[20..24].copy_from_slice(&comp32.to_le_bytes());
        cdfh[24..28].copy_from_slice(&uncomp32.to_le_bytes());
        cdfh[28..30].copy_from_slice(&name_len.to_le_bytes());
        cdfh[30..32].copy_from_slice(&extra_len.to_le_bytes());
        // 32..34 comment_len = 0, 34..36 disk_start = 0, 36..38 internal_attrs = 0
        cdfh[38..42].copy_from_slice(&external_attrs.to_le_bytes());
        cdfh[42..46].copy_from_slice(&offset32.to_le_bytes());

        self.cd_buffer.extend_from_slice(&cdfh);
        self.cd_buffer.extend_from_slice(name_bytes);
        if extra_len > 0 {
            self.cd_buffer.extend_from_slice(&0x0001u16.to_le_bytes());
            self.cd_buffer.extend_from_slice(&extra_data_len.to_le_bytes());
            if needs_zip64_sizes {
                self.cd_buffer.extend_from_slice(&size.to_le_bytes());
                self.cd_buffer.extend_from_slice(&size.to_le_bytes());
            }
            if needs_zip64_offset {
                self.cd_buffer.extend_from_slice(&header_start.to_le_bytes());
            }
        }

        self.entry_count += 1;
        Ok(())
    }

    fn add_directory(&mut self, name: &str, dos_time: u16, dos_date: u16) -> io::Result<()> {
        let name_bytes = name.as_bytes();
        let header_start = self.current_offset;
        self.write_lfh(name_bytes, 0, 0, dos_time, dos_date, false)?;
        self.push_cdfh(name_bytes, 0, 0, header_start, dos_time, dos_date, true)?;
        Ok(())
    }

    fn add_preread_file(
        &mut self,
        name: &str,
        payload: &[u8],
        crc32: u32,
        dos_time: u16,
        dos_date: u16,
    ) -> io::Result<()> {
        let name_bytes = name.as_bytes();
        let size = payload.len() as u64;
        let header_start = self.current_offset;
        self.write_lfh(name_bytes, crc32, size, dos_time, dos_date, false)?;
        if !payload.is_empty() {
            self.writer.write_all(payload)?;
            self.current_offset += size;
        }
        self.push_cdfh(name_bytes, crc32, size, header_start, dos_time, dos_date, false)?;
        Ok(())
    }

    fn begin_streamed_file(
        &mut self,
        name: &str,
        estimated_size: u64,
        dos_time: u16,
        dos_date: u16,
    ) -> io::Result<StreamedEntryState> {
        let name_bytes = name.as_bytes();
        let header_start = self.current_offset;
        // Reserve the 20-byte ZIP64 extra field whenever estimated size is at or near 4 GiB
        // so a slightly growing file never outgrows its 32-bit LFH slots.
        let zip64_lfh = estimated_size >= (ZIP64_U32_SENTINEL as u64).saturating_sub(64 * 1024 * 1024);
        self.write_lfh(name_bytes, 0, 0, dos_time, dos_date, zip64_lfh)?;
        // Flush the tiny LFH before streaming multi-MiB chunks so BufWriter stays empty
        // and subsequent chunks bypass BufWriter without a misaligned full-file memcpy.
        if estimated_size >= AtomicFileWriter::DEFAULT_BUFFER_SIZE as u64 {
            self.writer.flush()?;
        }
        Ok(StreamedEntryState {
            header_start,
            name_len: name_bytes.len() as u16,
            dos_time,
            dos_date,
            zip64_lfh,
        })
    }

    fn write_streamed_chunk(&mut self, chunk: &[u8]) -> io::Result<()> {
        self.writer.write_all(chunk)?;
        self.current_offset += chunk.len() as u64;
        Ok(())
    }

    fn finish_streamed_file(
        &mut self,
        name: &str,
        state: StreamedEntryState,
        actual_size: u64,
        crc32: u32,
    ) -> io::Result<()> {
        let (comp32, uncomp32) = if state.zip64_lfh {
            (ZIP64_U32_SENTINEL, ZIP64_U32_SENTINEL)
        } else {
            (actual_size as u32, actual_size as u32)
        };

        let mut patch12 = [0u8; 12];
        patch12[0..4].copy_from_slice(&crc32.to_le_bytes());
        patch12[4..8].copy_from_slice(&comp32.to_le_bytes());
        patch12[8..12].copy_from_slice(&uncomp32.to_le_bytes());

        let zip64_patch = if state.zip64_lfh {
            let mut patch16 = [0u8; 16];
            patch16[0..8].copy_from_slice(&actual_size.to_le_bytes());
            patch16[8..16].copy_from_slice(&actual_size.to_le_bytes());
            Some((state.header_start + 30 + state.name_len as u64 + 4, patch16))
        } else {
            None
        };

        // Defer LFH patching until finish() so BufWriter stays strictly sequential with zero flushes.
        self.pending_patches.push(LfhPatch {
            header_start: state.header_start,
            patch12,
            zip64_patch,
        });

        self.push_cdfh(
            name.as_bytes(),
            crc32,
            actual_size,
            state.header_start,
            state.dos_time,
            state.dos_date,
            false,
        )?;
        Ok(())
    }

    fn rollback_streamed_file(&mut self, state: StreamedEntryState) -> io::Result<()> {
        self.writer.seek(SeekFrom::Start(state.header_start))?;
        self.current_offset = state.header_start;
        self.any_rollback = true;
        Ok(())
    }

    fn finish(mut self) -> io::Result<(AtomicFileWriter, Option<u64>)> {
        let cd_offset = self.current_offset;
        let cd_size = self.cd_buffer.len() as u64;
        self.writer.write_all(&self.cd_buffer)?;
        self.current_offset += cd_size;

        let needs_zip64_eocd = self.needs_zip64
            || self.entry_count >= ZIP64_U16_SENTINEL as u64
            || cd_offset >= ZIP64_U32_SENTINEL as u64
            || cd_size >= ZIP64_U32_SENTINEL as u64;

        if needs_zip64_eocd {
            let zip64_eocd_offset = self.current_offset;
            let mut eocd64 = [0u8; 56];
            eocd64[0..4].copy_from_slice(&0x0606_4b50u32.to_le_bytes());
            eocd64[4..12].copy_from_slice(&44u64.to_le_bytes());
            eocd64[12..14].copy_from_slice(&45u16.to_le_bytes()); // version made by (DOS=0, ver=45)
            eocd64[14..16].copy_from_slice(&45u16.to_le_bytes()); // version needed
            // 16..20 disk_num = 0, 20..24 cd_disk_num = 0
            eocd64[24..32].copy_from_slice(&self.entry_count.to_le_bytes());
            eocd64[32..40].copy_from_slice(&self.entry_count.to_le_bytes());
            eocd64[40..48].copy_from_slice(&cd_size.to_le_bytes());
            eocd64[48..56].copy_from_slice(&cd_offset.to_le_bytes());
            self.writer.write_all(&eocd64)?;

            let mut locator = [0u8; 20];
            locator[0..4].copy_from_slice(&0x0706_4b50u32.to_le_bytes());
            // 4..8 disk_with_zip64_eocd = 0
            locator[8..16].copy_from_slice(&zip64_eocd_offset.to_le_bytes());
            locator[16..20].copy_from_slice(&1u32.to_le_bytes()); // number_of_disks = 1
            self.writer.write_all(&locator)?;

            self.current_offset += 76;
        }

        let entries16 = self.entry_count.min(ZIP64_U16_SENTINEL as u64) as u16;
        let cd_size32 = cd_size.min(ZIP64_U32_SENTINEL as u64) as u32;
        let cd_offset32 = cd_offset.min(ZIP64_U32_SENTINEL as u64) as u32;

        let mut eocd32 = [0u8; 22];
        eocd32[0..4].copy_from_slice(&0x0605_4b50u32.to_le_bytes());
        // 4..6 disk = 0, 6..8 cd_disk = 0
        eocd32[8..10].copy_from_slice(&entries16.to_le_bytes());
        eocd32[10..12].copy_from_slice(&entries16.to_le_bytes());
        eocd32[12..16].copy_from_slice(&cd_size32.to_le_bytes());
        eocd32[16..20].copy_from_slice(&cd_offset32.to_le_bytes());
        // 20..22 comment_len = 0
        self.writer.write_all(&eocd32)?;
        self.current_offset += 22;

        self.writer.flush()?;
        for patch in &self.pending_patches {
            self.writer
                .write_at_after_flush(patch.header_start + 14, &patch.patch12)?;
            if let Some((off, ref patch16)) = patch.zip64_patch {
                self.writer.write_at_after_flush(off, patch16)?;
            }
        }
        let truncate_to = if self.any_rollback {
            Some(self.current_offset)
        } else {
            None
        };
        Ok((self.writer, truncate_to))
    }
}

/// Reusable buffer pool bounded by bucket caps.
pub(crate) struct BufferPool {
    small: Vec<Vec<u8>>,
    medium: Vec<Vec<u8>>,
}

impl BufferPool {
    pub(crate) fn new() -> Self {
        Self {
            small: Vec::with_capacity(64),
            medium: Vec::with_capacity(MAX_MEDIUM_POOL_BUFFERS),
        }
    }

    pub(crate) fn acquire(&mut self, estimated_size: usize) -> Vec<u8> {
        let target = estimated_size
            .clamp(4096, SMALL_FILE_THRESHOLD as usize)
            .next_power_of_two()
            .min(SMALL_FILE_THRESHOLD as usize);

        if target <= SMALL_BUF_BUCKET_LIMIT {
            if let Some(mut buf) = self.small.pop() {
                if buf.len() < target {
                    buf.resize(target, 0);
                }
                return buf;
            }
            vec![0u8; target]
        } else {
            if let Some(pos) = self
                .medium
                .iter()
                .enumerate()
                .filter(|(_, b)| b.len() >= target)
                .min_by_key(|(_, b)| b.len())
                .map(|(i, _)| i)
            {
                return self.medium.swap_remove(pos);
            }
            if let Some(mut buf) = self.medium.pop() {
                if buf.len() < target {
                    buf.resize(target, 0);
                }
                return buf;
            }
            vec![0u8; target]
        }
    }

    pub(crate) fn release(&mut self, buf: Vec<u8>) {
        if buf.len() <= SMALL_BUF_BUCKET_LIMIT {
            if self.small.len() < MAX_SMALL_POOL_BUFFERS {
                self.small.push(buf);
            }
        } else if buf.len() <= SMALL_FILE_THRESHOLD as usize
            && self.medium.len() < MAX_MEDIUM_POOL_BUFFERS
        {
            self.medium.push(buf);
        }
    }
}

struct SmallReadJob {
    idx: usize,
    estimated_size: u64,
}

enum ReadOutcome {
    Ok {
        buf: Option<Vec<u8>>,
        len: usize,
        crc32: u32,
    },
    Skipped(String),
    ExceededThreshold,
    Cancelled,
}

struct SmallReadResult {
    idx: usize,
    outcome: ReadOutcome,
}

fn send_job_with_control(
    work_tx: &crossbeam_channel::Sender<SmallReadJob>,
    mut job: SmallReadJob,
    cancellation: Option<&CancellationToken>,
) -> Result<(), ArchiveError> {
    if let Some(token) = cancellation {
        token.check_cancelled()?;
    }
    loop {
        match work_tx.try_send(job) {
            Ok(()) => return Ok(()),
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                return Err(ArchiveError::Cancelled);
            }
            Err(crossbeam_channel::TrySendError::Full(returned)) => {
                if let Some(token) = cancellation {
                    token.check_cancelled()?;
                }
                match work_tx.send_timeout(returned, Duration::from_millis(50)) {
                    Ok(()) => return Ok(()),
                    Err(crossbeam_channel::SendTimeoutError::Timeout(retry)) => {
                        job = retry;
                    }
                    Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => {
                        return Err(ArchiveError::Cancelled);
                    }
                }
            }
        }
    }
}

fn read_small_file_with_pool(
    job: &SmallReadJob,
    disk_path: &Path,
    roots: &[PreNormalizedRoot],
    pool: &Mutex<BufferPool>,
    cancellation: Option<&CancellationToken>,
) -> ReadOutcome {
    if let Some(token) = cancellation
        && token.check_cancelled().is_err()
    {
        return ReadOutcome::Cancelled;
    }

    let mut file = match open_entry_read(disk_path, roots) {
        Ok(f) => f,
        Err(e) => return ReadOutcome::Skipped(e.to_string()),
    };

    if job.estimated_size == 0 {
        let mut stack_buf = [0u8; 4096];
        loop {
            match file.read(&mut stack_buf) {
                Ok(0) => {
                    return ReadOutcome::Ok {
                        buf: None,
                        len: 0,
                        crc32: 0,
                    };
                }
                Ok(n) => {
                    let mut buf = pool.lock().unwrap_or_else(|e| e.into_inner()).acquire(n.max(4096));
                    buf[..n].copy_from_slice(&stack_buf[..n]);
                    return finish_small_read(file, buf, n, pool, cancellation);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return ReadOutcome::Skipped(format!("I/O read error midway: {}", e)),
            }
        }
    }

    let buf = pool
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .acquire(job.estimated_size as usize);
    finish_small_read(file, buf, 0, pool, cancellation)
}

fn finish_small_read(
    mut file: File,
    mut buf: Vec<u8>,
    mut total: usize,
    pool: &Mutex<BufferPool>,
    cancellation: Option<&CancellationToken>,
) -> ReadOutcome {
    let limit = SMALL_FILE_THRESHOLD as usize;
    loop {
        if let Some(token) = cancellation
            && token.check_cancelled().is_err()
        {
            pool.lock().unwrap_or_else(|e| e.into_inner()).release(buf);
            return ReadOutcome::Cancelled;
        }

        if total == buf.len() {
            if total >= limit {
                let mut probe = [0u8; 1];
                loop {
                    match file.read(&mut probe) {
                        Ok(0) => {
                            let crc32 = crc32fast::hash(&buf[..total]);
                            return ReadOutcome::Ok {
                                buf: Some(buf),
                                len: total,
                                crc32,
                            };
                        }
                        Ok(_) => {
                            pool.lock().unwrap_or_else(|e| e.into_inner()).release(buf);
                            return ReadOutcome::ExceededThreshold;
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            pool.lock().unwrap_or_else(|e| e.into_inner()).release(buf);
                            return ReadOutcome::Skipped(format!("I/O read error midway: {}", e));
                        }
                    }
                }
            }
            let next_cap = (buf.len() * 2).clamp(64 * 1024, limit);
            buf.resize(next_cap, 0);
        }

        match file.read(&mut buf[total..]) {
            Ok(0) => {
                let crc32 = crc32fast::hash(&buf[..total]);
                return ReadOutcome::Ok {
                    buf: Some(buf),
                    len: total,
                    crc32,
                };
            }
            Ok(n) => {
                total += n;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                pool.lock().unwrap_or_else(|e| e.into_inner()).release(buf);
                return ReadOutcome::Skipped(format!("I/O read error midway: {}", e));
            }
        }
    }
}

enum LargeChunkMsg {
    Data { buf: Vec<u8>, len: usize },
    Eof { buf: Vec<u8>, crc32: u32 },
    Error { buf: Vec<u8>, err: io::Error },
    Cancelled(Vec<u8>),
}

fn read_chunk_exact_or_eof(
    file: &mut File,
    buf: &mut [u8],
    cancellation: Option<&CancellationToken>,
) -> Result<usize, Option<io::Error>> {
    let mut filled = 0usize;
    while filled < buf.len() {
        if let Some(token) = cancellation
            && token.check_cancelled().is_err()
        {
            return Err(None);
        }
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Some(e)),
        }
    }
    Ok(filled)
}

#[allow(clippy::too_many_arguments)]
fn stream_large_file(
    entry: &DiscoveredEntry,
    roots: &[PreNormalizedRoot],
    zip_writer: &mut StoredZipWriter,
    large_bufs: &mut Option<(Vec<u8>, Vec<u8>)>,
    chunk_size: usize,
    dos_time: u16,
    dos_date: u16,
    cancellation: Option<&CancellationToken>,
    reporter: &mut ProgressReporter,
    has_progress_tx: bool,
    bytes_written: &mut u64,
    files_archived: usize,
    warnings: &mut Vec<ArchiveWarning>,
) -> Result<bool, ArchiveError> {
    if let Some(token) = cancellation {
        token.check_cancelled()?;
    }

    let mut file = match open_entry_read(&entry.disk_path, roots) {
        Ok(f) => f,
        Err(e) => {
            let warn = ArchiveWarning::FileReadSkipped {
                path: entry.disk_path.clone(),
                reason: e.to_string(),
            };
            tracing::warn!("{}", warn);
            warnings.push(warn);
            return Ok(false);
        }
    };

    let state =
        zip_writer.begin_streamed_file(&entry.archive_path, entry.size, dos_time, dos_date)?;

    let (buf_a, buf_b) = large_bufs.take().unwrap_or_else(|| {
        (vec![0u8; chunk_size], vec![0u8; chunk_size])
    });

    let mut streamed_bytes = 0u64;
    let mut last_reported_bytes = *bytes_written;
    let mut recovered_a: Option<Vec<u8>> = None;
    let mut recovered_b: Option<Vec<u8>> = None;

    let outcome: Result<bool, ArchiveError> = std::thread::scope(|s| {
        let (empty_tx, empty_rx) = crossbeam_channel::bounded::<Vec<u8>>(2);
        let (full_tx, full_rx) = crossbeam_channel::bounded::<LargeChunkMsg>(2);
        let empty_rx_reclaim = empty_rx.clone();

        let _ = empty_tx.send(buf_a);
        let _ = empty_tx.send(buf_b);

        let reader_handle = s.spawn(move || {
            let mut hasher = crc32fast::Hasher::new();
            while let Ok(mut buf) = empty_rx.recv() {
                match read_chunk_exact_or_eof(&mut file, &mut buf, cancellation) {
                    Ok(0) => {
                        let _ = full_tx.send(LargeChunkMsg::Eof {
                            buf,
                            crc32: hasher.finalize(),
                        });
                        break;
                    }
                    Ok(len) => {
                        hasher.update(&buf[..len]);
                        if full_tx.send(LargeChunkMsg::Data { buf, len }).is_err() {
                            break;
                        }
                    }
                    Err(None) => {
                        let _ = full_tx.send(LargeChunkMsg::Cancelled(buf));
                        break;
                    }
                    Err(Some(err)) => {
                        let _ = full_tx.send(LargeChunkMsg::Error { buf, err });
                        break;
                    }
                }
            }
        });

        let mut res = (|| -> Result<bool, ArchiveError> {
            loop {
                if let Some(token) = cancellation {
                    token.check_cancelled()?;
                }
                match full_rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(LargeChunkMsg::Data { buf, len }) => {
                        if !state.zip64_lfh && streamed_bytes + (len as u64) >= ZIP64_U32_SENTINEL as u64 {
                            // File grew from <3.9 GiB at open to >=4 GiB mid-stream without ZIP64 LFH space.
                            recovered_a = Some(buf);
                            zip_writer.rollback_streamed_file(state)?;
                            *bytes_written -= streamed_bytes;
                            let warn = ArchiveWarning::FileReadSkipped {
                                path: entry.disk_path.clone(),
                                reason: "File grew past 4 GiB boundary mid-stream".to_string(),
                            };
                            tracing::warn!("{}", warn);
                            warnings.push(warn);
                            return Ok(false);
                        }
                        if let Err(e) = zip_writer.write_streamed_chunk(&buf[..len]) {
                            tracing::error!(
                                "Write failed to archive for entry '{}': {}",
                                entry.archive_path,
                                e
                            );
                            return Err(ArchiveError::Io(e));
                        }
                        streamed_bytes += len as u64;
                        *bytes_written += len as u64;
                        if has_progress_tx && *bytes_written - last_reported_bytes >= 1024 * 1024 {
                            last_reported_bytes = *bytes_written;
                            reporter.send_throttled(
                                OperationStage::Archiving,
                                *bytes_written,
                                files_archived,
                                None,
                            );
                        }
                        let _ = empty_tx.send(buf);
                    }
                    Ok(LargeChunkMsg::Eof { buf, crc32 }) => {
                        recovered_a = Some(buf);
                        zip_writer.finish_streamed_file(
                            &entry.archive_path,
                            state,
                            streamed_bytes,
                            crc32,
                        )?;
                        return Ok(true);
                    }
                    Ok(LargeChunkMsg::Error { buf, err }) => {
                        recovered_a = Some(buf);
                        zip_writer.rollback_streamed_file(state)?;
                        *bytes_written -= streamed_bytes;
                        let warn = ArchiveWarning::FileReadSkipped {
                            path: entry.disk_path.clone(),
                            reason: format!("I/O read error midway: {}", err),
                        };
                        tracing::warn!("{}", warn);
                        warnings.push(warn);
                        return Ok(false);
                    }
                    Ok(LargeChunkMsg::Cancelled(buf)) => {
                        recovered_a = Some(buf);
                        return Err(ArchiveError::Cancelled);
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                        return Err(ArchiveError::Cancelled);
                    }
                }
            }
        })();

        // Ensure reader thread unblocks cleanly on early return/cancel/error before joining.
        drop(full_rx);
        drop(empty_tx);
        let _ = reader_handle.join();
        while let Ok(buf) = empty_rx_reclaim.try_recv() {
            if recovered_a.is_none() {
                recovered_a = Some(buf);
            } else if recovered_b.is_none() {
                recovered_b = Some(buf);
            }
        }
        if let Err(ArchiveError::Cancelled) = res {
            res = Err(ArchiveError::Cancelled);
        }
        res
    });

    if let (Some(a), Some(b)) = (recovered_a, recovered_b) {
        *large_bufs = Some((a, b));
    }

    outcome
}

/// Creates an uncompressed ("Store") `.zip`, `.osz`, `.osk`, `.qp`, or `.qs` archive from `sources`.
pub fn create_archive(
    sources: &[PathBuf],
    custom_name: Option<&str>,
    options: &ZipOptions,
    cancellation: Option<&CancellationToken>,
    progress_tx: Option<crossbeam_channel::Sender<ProgressUpdate>>,
) -> Result<ArchiveResult, ArchiveError> {
    create_archive_with_id(sources, custom_name, options, cancellation, progress_tx, None)
}

/// Creates an uncompressed ("Store") `.zip`, `.osz`, `.osk`, `.qp`, or `.qs` archive from `sources`
/// with an optional caller-supplied `operation_id` for progress updates.
pub fn create_archive_with_id(
    sources: &[PathBuf],
    custom_name: Option<&str>,
    options: &ZipOptions,
    cancellation: Option<&CancellationToken>,
    progress_tx: Option<crossbeam_channel::Sender<ProgressUpdate>>,
    operation_id: Option<&str>,
) -> Result<ArchiveResult, ArchiveError> {
    if let Some(token) = cancellation {
        token.check_cancelled()?;
    }
    let scan_result = scan_sources(sources, options.predict_ext)?;
    create_archive_from_scan_with_id(
        sources,
        scan_result,
        custom_name,
        options,
        cancellation,
        progress_tx,
        operation_id,
    )
}

/// Creates an uncompressed ("Store") `.zip`, `.osz`, `.osk`, `.qp`, or `.qs` archive from an existing `PreScanResult`.
pub fn create_archive_from_scan(
    sources: &[PathBuf],
    scan_result: PreScanResult,
    custom_name: Option<&str>,
    options: &ZipOptions,
    cancellation: Option<&CancellationToken>,
    progress_tx: Option<crossbeam_channel::Sender<ProgressUpdate>>,
) -> Result<ArchiveResult, ArchiveError> {
    create_archive_from_scan_with_id(
        sources,
        scan_result,
        custom_name,
        options,
        cancellation,
        progress_tx,
        None,
    )
}

/// Creates an uncompressed ("Store") `.zip`, `.osz`, `.osk`, `.qp`, or `.qs` archive from an existing `PreScanResult`
/// with an optional caller-supplied `operation_id` for progress updates.
pub fn create_archive_from_scan_with_id(
    sources: &[PathBuf],
    scan_result: PreScanResult,
    custom_name: Option<&str>,
    options: &ZipOptions,
    cancellation: Option<&CancellationToken>,
    progress_tx: Option<crossbeam_channel::Sender<ProgressUpdate>>,
    operation_id: Option<&str>,
) -> Result<ArchiveResult, ArchiveError> {
    let local_pool = Mutex::new(BufferPool::new());
    create_archive_from_scan_with_pool(
        sources,
        scan_result,
        custom_name,
        options,
        cancellation,
        progress_tx,
        operation_id,
        &local_pool,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn create_archive_from_scan_with_pool(
    sources: &[PathBuf],
    scan_result: PreScanResult,
    custom_name: Option<&str>,
    options: &ZipOptions,
    cancellation: Option<&CancellationToken>,
    progress_tx: Option<crossbeam_channel::Sender<ProgressUpdate>>,
    operation_id: Option<&str>,
    shared_pool: &Mutex<BufferPool>,
) -> Result<ArchiveResult, ArchiveError> {
    let start_time = Instant::now();
    let mut warnings = Vec::new();

    if let Some(token) = cancellation {
        token.check_cancelled()?;
    }

    if scan_result.entries.is_empty() {
        return Err(ArchiveError::EmptySource);
    }

    let folder_name = match custom_name {
        Some(name) => {
            validate_archive_name(name)?;
            name.to_string()
        }
        None => derive_archive_name(sources, &scan_result)?,
    };

    let extension = if options.predict_ext {
        scan_result.predicted_extension
    } else {
        ArchiveExtension::Zip
    };

    let full_archive_filename = format!("{}{}", folder_name, extension.as_str());

    let output_dir = normalize_output_path(&match &options.destination_dir {
        Some(dir) => dir.clone(),
        None => scan_result
            .selection_root
            .clone()
            .or_else(|| sources.first().and_then(|s| s.parent()).map(|p| p.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from(".")),
    });

    let norm_sources: Vec<PathBuf> = sources.iter().map(|s| normalize_extended_path(s)).collect();

    // Reject circular output target inside a source folder
    for (src, norm_src) in sources.iter().zip(&norm_sources) {
        if norm_src.is_dir() && is_same_or_child_path(&output_dir, norm_src) {
            return Err(ArchiveError::CircularOutputTarget {
                source_path: src.clone(),
                output_path: strip_extended_prefix(&output_dir),
            });
        }
    }

    std::fs::create_dir_all(&output_dir)?;
    let target_path = normalize_output_path(&output_dir.join(&full_archive_filename));

    for norm_src in &norm_sources {
        if norm_src.is_file() && norm_src == &target_path {
            return Err(ArchiveError::TargetOverwritesSource(strip_extended_prefix(
                &target_path,
            )));
        }
    }

    let has_progress_tx = progress_tx.is_some();
    let op_id = operation_id
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("zip-{}", fastrand::u64(..)));
    let mut reporter = ProgressReporter::new(
        op_id,
        folder_name.clone(),
        scan_result.total_bytes,
        scan_result.total_files,
        progress_tx,
    );

    reporter.send_immediate(OperationStage::Archiving, 0, 0, None);

    let writer_buf_size = options.buffer_size.max(AtomicFileWriter::DEFAULT_BUFFER_SIZE);
    let mut atomic_writer =
        AtomicFileWriter::with_buffer_size_existing_parent(&target_path, writer_buf_size)?;
    let estimated_archive_size = scan_result
        .total_bytes
        .saturating_add((scan_result.entries.len() as u64).saturating_mul(160))
        .saturating_add(256);
    atomic_writer.preallocate(estimated_archive_size);

    let mut zip_writer = StoredZipWriter::new(atomic_writer, scan_result.entries.len());
    let normalized_roots = build_normalized_roots(sources);
    let mut dos_dt_cache = DosDateTimeCache::new();

    let num_workers = options
        .max_threads
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
        })
        .clamp(1, 16);
    let max_in_flight_jobs = (num_workers * 8).clamp(16, 128);
    let large_chunk_size = options.buffer_size.clamp(1024 * 1024, 8 * 1024 * 1024);

    let mut bytes_written = 0u64;
    let mut files_archived = 0usize;
    let mut large_bufs: Option<(Vec<u8>, Vec<u8>)> = None;

    let entries = &scan_result.entries;
    let total_entries = entries.len();

    if scan_result.total_files == 0 {
        // Directory-only archive: no worker threads needed.
        for entry in entries {
            if let Some(token) = cancellation {
                token.check_cancelled()?;
            }
            let (dos_time, dos_date) = dos_dt_cache.get_or_default(entry.modified, options.keep_mtime);
            zip_writer.add_directory(&entry.archive_path, dos_time, dos_date)?;
        }
    } else if num_workers == 1 {
        // Direct single-thread path: avoids worker thread & channel overhead on small/medium files.
        let mut last_report_bytes = 0u64;
        for entry in entries {
            if let Some(token) = cancellation {
                token.check_cancelled()?;
            }
            if entry.is_dir {
                let (dos_time, dos_date) =
                    dos_dt_cache.get_or_default(entry.modified, options.keep_mtime);
                zip_writer.add_directory(&entry.archive_path, dos_time, dos_date)?;
                continue;
            }
            let (dos_time, dos_date) =
                dos_dt_cache.get_or_default(entry.modified, options.keep_mtime);
            if entry.size > SMALL_FILE_THRESHOLD {
                let archived = stream_large_file(
                    entry,
                    &normalized_roots,
                    &mut zip_writer,
                    &mut large_bufs,
                    large_chunk_size,
                    dos_time,
                    dos_date,
                    cancellation,
                    &mut reporter,
                    has_progress_tx,
                    &mut bytes_written,
                    files_archived,
                    &mut warnings,
                )?;
                if archived {
                    files_archived += 1;
                    if has_progress_tx {
                        last_report_bytes = bytes_written;
                        reporter.send_throttled(
                            OperationStage::Archiving,
                            bytes_written,
                            files_archived,
                            None,
                        );
                    }
                }
                continue;
            }
            let job = SmallReadJob {
                idx: 0,
                estimated_size: entry.size,
            };
            match read_small_file_with_pool(
                &job,
                &entry.disk_path,
                &normalized_roots,
                shared_pool,
                cancellation,
            ) {
                ReadOutcome::Ok { buf, len, crc32 } => {
                    let write_res = match buf.as_deref() {
                        Some(slice) => zip_writer.add_preread_file(
                            &entry.archive_path,
                            &slice[..len],
                            crc32,
                            dos_time,
                            dos_date,
                        ),
                        None => zip_writer.add_preread_file(
                            &entry.archive_path,
                            &[],
                            0,
                            dos_time,
                            dos_date,
                        ),
                    };
                    if let Some(b) = buf {
                        shared_pool
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .release(b);
                    }
                    if let Err(e) = write_res {
                        return Err(ArchiveError::Io(e));
                    }
                    bytes_written += len as u64;
                    files_archived += 1;
                    if has_progress_tx
                        && ((files_archived & 63) == 0
                            || bytes_written - last_report_bytes >= 512 * 1024)
                    {
                        last_report_bytes = bytes_written;
                        reporter.send_throttled(
                            OperationStage::Archiving,
                            bytes_written,
                            files_archived,
                            None,
                        );
                    }
                }
                ReadOutcome::Skipped(reason) => {
                    let warn = ArchiveWarning::FileReadSkipped {
                        path: entry.disk_path.clone(),
                        reason,
                    };
                    tracing::warn!("{}", warn);
                    warnings.push(warn);
                }
                ReadOutcome::ExceededThreshold => {
                    let archived = stream_large_file(
                        entry,
                        &normalized_roots,
                        &mut zip_writer,
                        &mut large_bufs,
                        large_chunk_size,
                        dos_time,
                        dos_date,
                        cancellation,
                        &mut reporter,
                        has_progress_tx,
                        &mut bytes_written,
                        files_archived,
                        &mut warnings,
                    )?;
                    if archived {
                        files_archived += 1;
                    }
                }
                ReadOutcome::Cancelled => return Err(ArchiveError::Cancelled),
            }
        }
    } else {
        let roots_ref = &normalized_roots;
        let pool_ref = shared_pool;

        std::thread::scope(|s| -> Result<(), ArchiveError> {
            let (work_tx, work_rx) =
                crossbeam_channel::bounded::<SmallReadJob>(max_in_flight_jobs + 4);
            let (done_tx, done_rx) = crossbeam_channel::unbounded::<SmallReadResult>();

            for _ in 0..num_workers {
                let rx = work_rx.clone();
                let tx = done_tx.clone();
                s.spawn(move || {
                    while let Ok(job) = rx.recv() {
                        let outcome = read_small_file_with_pool(
                            &job,
                            &entries[job.idx].disk_path,
                            roots_ref,
                            pool_ref,
                            cancellation,
                        );
                        if tx.send(SmallReadResult { idx: job.idx, outcome }).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(work_rx);
            drop(done_tx);

            let res = (|| -> Result<(), ArchiveError> {
                let mut next_write_idx = 0usize;
                let mut next_dispatch_idx = 0usize;
                let mut in_flight_jobs = 0usize;
                let mut in_flight_bytes = 0usize;
                let mut ring: VecDeque<Option<ReadOutcome>> = VecDeque::with_capacity(max_in_flight_jobs);
                let mut last_report_bytes = 0u64;

                while next_write_idx < total_entries {
                    if let Some(token) = cancellation {
                        token.check_cancelled()?;
                    }

                    // 1. Dispatch small/medium files into the bounded worker window.
                    while next_dispatch_idx < total_entries {
                        let entry = &entries[next_dispatch_idx];
                        if entry.is_dir {
                            next_dispatch_idx += 1;
                            continue;
                        }
                        if entry.size > SMALL_FILE_THRESHOLD {
                            // Stop prefetching past a large file so sequential I/O stays uncontended.
                            break;
                        }
                        let est_budget = (entry.size as usize).max(4096);
                        if in_flight_jobs >= max_in_flight_jobs
                            || (in_flight_jobs > 0 && in_flight_bytes + est_budget > MAX_IN_FLIGHT_BYTES)
                        {
                            break;
                        }
                        let job = SmallReadJob {
                            idx: next_dispatch_idx,
                            estimated_size: entry.size,
                        };
                        send_job_with_control(&work_tx, job, cancellation)?;
                        in_flight_jobs += 1;
                        in_flight_bytes += est_budget;
                        next_dispatch_idx += 1;
                    }

                    // 2. Drain ready entries sequentially from `next_write_idx`.
                    while next_write_idx < total_entries {
                        let entry = &entries[next_write_idx];
                        if entry.is_dir {
                            let (dos_time, dos_date) =
                                dos_dt_cache.get_or_default(entry.modified, options.keep_mtime);
                            zip_writer.add_directory(&entry.archive_path, dos_time, dos_date)?;
                            let _ = ring.pop_front();
                            next_write_idx += 1;
                            if next_dispatch_idx < next_write_idx {
                                next_dispatch_idx = next_write_idx;
                            }
                            continue;
                        }

                        if entry.size > SMALL_FILE_THRESHOLD {
                            let (dos_time, dos_date) =
                                dos_dt_cache.get_or_default(entry.modified, options.keep_mtime);
                            let archived = stream_large_file(
                                entry,
                                roots_ref,
                                &mut zip_writer,
                                &mut large_bufs,
                                large_chunk_size,
                                dos_time,
                                dos_date,
                                cancellation,
                                &mut reporter,
                                has_progress_tx,
                                &mut bytes_written,
                                files_archived,
                                &mut warnings,
                            )?;
                            if archived {
                                files_archived += 1;
                                if has_progress_tx {
                                    last_report_bytes = bytes_written;
                                    reporter.send_throttled(
                                        OperationStage::Archiving,
                                        bytes_written,
                                        files_archived,
                                        None,
                                    );
                                }
                            }
                            let _ = ring.pop_front();
                            next_write_idx += 1;
                            if next_dispatch_idx < next_write_idx {
                                next_dispatch_idx = next_write_idx;
                            }
                            // Re-fill dispatch window with small files after the large file.
                            break;
                        }

                        // Small/medium file: check if slot 0 is ready.
                        let ready = matches!(ring.front(), Some(Some(_)));
                        if !ready {
                            break;
                        }
                        let outcome = ring.pop_front().flatten().unwrap();
                        in_flight_jobs -= 1;
                        in_flight_bytes -= (entry.size as usize).max(4096);

                        match outcome {
                            ReadOutcome::Ok { buf, len, crc32 } => {
                                let (dos_time, dos_date) =
                                    dos_dt_cache.get_or_default(entry.modified, options.keep_mtime);
                                let write_res = match buf.as_deref() {
                                    Some(slice) => zip_writer.add_preread_file(
                                        &entry.archive_path,
                                        &slice[..len],
                                        crc32,
                                        dos_time,
                                        dos_date,
                                    ),
                                    None => zip_writer.add_preread_file(
                                        &entry.archive_path,
                                        &[],
                                        0,
                                        dos_time,
                                        dos_date,
                                    ),
                                };
                                if let Some(b) = buf {
                                    pool_ref.lock().unwrap_or_else(|e| e.into_inner()).release(b);
                                }
                                if let Err(e) = write_res {
                                    tracing::error!(
                                        "Write failed to archive for entry '{}': {}",
                                        entry.archive_path,
                                        e
                                    );
                                    return Err(ArchiveError::Io(e));
                                }
                                bytes_written += len as u64;
                                files_archived += 1;
                                if has_progress_tx
                                    && ((files_archived & 63) == 0
                                        || bytes_written - last_report_bytes >= 512 * 1024)
                                {
                                    last_report_bytes = bytes_written;
                                    reporter.send_throttled(
                                        OperationStage::Archiving,
                                        bytes_written,
                                        files_archived,
                                        None,
                                    );
                                }
                            }
                            ReadOutcome::Skipped(reason) => {
                                let warn = ArchiveWarning::FileReadSkipped {
                                    path: entry.disk_path.clone(),
                                    reason,
                                };
                                tracing::warn!("{}", warn);
                                warnings.push(warn);
                            }
                            ReadOutcome::ExceededThreshold => {
                                let (dos_time, dos_date) =
                                    dos_dt_cache.get_or_default(entry.modified, options.keep_mtime);
                                let archived = stream_large_file(
                                    entry,
                                    roots_ref,
                                    &mut zip_writer,
                                    &mut large_bufs,
                                    large_chunk_size,
                                    dos_time,
                                    dos_date,
                                    cancellation,
                                    &mut reporter,
                                    has_progress_tx,
                                    &mut bytes_written,
                                    files_archived,
                                    &mut warnings,
                                )?;
                                if archived {
                                    files_archived += 1;
                                }
                            }
                            ReadOutcome::Cancelled => {
                                return Err(ArchiveError::Cancelled);
                            }
                        }

                        next_write_idx += 1;
                    }

                    if next_write_idx >= total_entries {
                        break;
                    }

                    // If we didn't finish `next_write_idx` because we need a worker result:
                    if !entries[next_write_idx].is_dir
                        && entries[next_write_idx].size <= SMALL_FILE_THRESHOLD
                        && !matches!(ring.front(), Some(Some(_)))
                    {
                        // Refill dispatch window before blocking so workers stay busy.
                        while next_dispatch_idx < total_entries {
                            let entry = &entries[next_dispatch_idx];
                            if entry.is_dir {
                                next_dispatch_idx += 1;
                                continue;
                            }
                            if entry.size > SMALL_FILE_THRESHOLD {
                                break;
                            }
                            let est_budget = (entry.size as usize).max(4096);
                            if in_flight_jobs >= max_in_flight_jobs
                                || (in_flight_jobs > 0
                                    && in_flight_bytes + est_budget > MAX_IN_FLIGHT_BYTES)
                            {
                                break;
                            }
                            let job = SmallReadJob {
                                idx: next_dispatch_idx,
                                estimated_size: entry.size,
                            };
                            send_job_with_control(&work_tx, job, cancellation)?;
                            in_flight_jobs += 1;
                            in_flight_bytes += est_budget;
                            next_dispatch_idx += 1;
                        }

                        match done_rx.recv_timeout(Duration::from_millis(50)) {
                            Ok(msg) => {
                                insert_ring_result(&mut ring, next_write_idx, msg);
                                while let Ok(extra) = done_rx.try_recv() {
                                    insert_ring_result(&mut ring, next_write_idx, extra);
                                }
                            }
                            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                                return Err(ArchiveError::Cancelled);
                            }
                        }
                    }
                }

                Ok(())
            })();

            // Always close work_tx before thread::scope joins workers, even on error/cancellation.
            drop(work_tx);
            // Release any completed pooled buffers still sitting in ring on early exit.
            drop(done_rx);
            res
        })?;
    }

    if let Some(token) = cancellation {
        token.check_cancelled()?;
    }

    reporter.send_immediate(OperationStage::Finalizing, bytes_written, files_archived, None);

    let (mut atomic_writer, truncate_len) = zip_writer.finish()?;
    if let Some(len) = truncate_len {
        atomic_writer.set_len(len)?;
    }
    let mtime = if options.keep_mtime {
        scan_result.max_modified
    } else {
        None
    };
    let (final_path, mtime_err) = atomic_writer.commit_with_mtime(mtime)?;
    if let Some(e) = mtime_err {
        warnings.push(ArchiveWarning::MetadataFailed {
            path: final_path.clone(),
            reason: e.to_string(),
        });
    }

    if options.delete_original {
        reporter.send_immediate(OperationStage::CleaningUp, bytes_written, files_archived, None);
        let has_skipped_files = warnings
            .iter()
            .any(|w| matches!(w, ArchiveWarning::FileReadSkipped { .. }));
        if has_skipped_files {
            for src in sources {
                let warn = ArchiveWarning::DeletionFailed {
                    path: src.clone(),
                    reason: "Skipped source deletion because one or more files could not be read and were omitted from archive".to_string(),
                };
                tracing::warn!("{}", warn);
                warnings.push(warn);
            }
        } else {
            for (src, norm_src) in sources.iter().zip(&norm_sources) {
                let res = if norm_src.is_dir() {
                    safe_delete_dir_all(norm_src, 5, Duration::from_millis(150))
                } else {
                    safe_delete_file(norm_src, 5, Duration::from_millis(150))
                };

                if let Err(e) = res {
                    let warn = ArchiveWarning::DeletionFailed {
                        path: src.clone(),
                        reason: e.to_string(),
                    };
                    tracing::warn!("{}", warn);
                    warnings.push(warn);
                }
            }
        }
    }

    reporter.send_immediate(OperationStage::Completed, bytes_written, files_archived, None);

    Ok(ArchiveResult {
        output_path: strip_extended_prefix(&final_path),
        bytes_written,
        files_archived,
        total_files: scan_result.total_files,
        elapsed: start_time.elapsed(),
        warnings,
    })
}

#[inline]
fn insert_ring_result(
    ring: &mut VecDeque<Option<ReadOutcome>>,
    next_write_idx: usize,
    msg: SmallReadResult,
) {
    if msg.idx < next_write_idx {
        return;
    }
    let slot = msg.idx - next_write_idx;
    while ring.len() <= slot {
        ring.push_back(None);
    }
    ring[slot] = Some(msg.outcome);
}

/// Derives a valid archive name from sources or their parent directory.
fn derive_archive_name(sources: &[PathBuf], scan: &PreScanResult) -> Result<String, ArchiveError> {
    if sources.len() == 1 {
        let name = sources[0]
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "Archive".to_string());
        if validate_archive_name(&name).is_ok() {
            return Ok(name);
        }
    } else if let Some(ref root) = scan.selection_root
        && let Some(dir_name) = root.file_name().map(|n| n.to_string_lossy().to_string())
        && validate_archive_name(&dir_name).is_ok()
    {
        return Ok(dir_name);
    }

    Ok("Archive".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use tempfile::tempdir;

    #[test]
    fn test_create_archive_basic() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let folder = dir.path().join("TestFolder");
        std::fs::create_dir(&folder)?;

        let mut file1 = File::create(folder.join("test1.txt"))?;
        file1.write_all(b"Hello from test1")?;

        let mut file2 = File::create(folder.join("test2.txt"))?;
        file2.write_all(b"Hello from test2")?;

        let options = ZipOptions {
            predict_ext: false,
            ..Default::default()
        };

        let result = create_archive(
            std::slice::from_ref(&folder),
            Some("OutputZip"),
            &options,
            None,
            None,
        )?;

        assert!(result.output_path.exists());
        assert_eq!(result.files_archived, 2);
        assert_eq!(result.total_files, 2);
        assert!(result.bytes_written > 0);

        let file = File::open(&result.output_path)?;
        let mut archive = zip::ZipArchive::new(file)?;
        assert_eq!(archive.len(), 2);

        let mut s1 = String::new();
        archive.by_name("test1.txt")?.read_to_string(&mut s1)?;
        assert_eq!(s1, "Hello from test1");

        let mut s2 = String::new();
        archive.by_name("test2.txt")?.read_to_string(&mut s2)?;
        assert_eq!(s2, "Hello from test2");
        Ok(())
    }

    #[test]
    fn test_create_archive_predict_osz() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let folder = dir.path().join("Beatmap");
        std::fs::create_dir(&folder)?;

        let mut osu = File::create(folder.join("map.osu"))?;
        osu.write_all(b"osu file format v14\n[General]\nAudioFilename: audio.mp3\n")?;

        let options = ZipOptions {
            predict_ext: true,
            ..Default::default()
        };

        let result = create_archive(std::slice::from_ref(&folder), None, &options, None, None)?;
        assert!(result.output_path.to_string_lossy().ends_with(".osz"));
        assert!(result.output_path.exists());
        Ok(())
    }

    #[test]
    fn test_dos_datetime_matches_zip_datetime() {
        let test_secs: &[i64] = &[
            0,          // 1970-01-01 (clamped to 1980)
            315_532_800, // 1980-01-01 00:00:00
            951_782_400, // 2000-02-29 00:00:00
            1_709_164_800, // 2024-02-29 00:00:00
            1_765_814_455, // 2025-12-15 16:00:55
            4_354_819_198, // 2107-12-31 23:59:58
            4_386_355_200, // 2108-12-31 (clamped to 2107)
        ];

        for &secs in test_secs {
            let st = UNIX_EPOCH + Duration::from_secs(secs as u64);
            let zdt = system_time_to_zip_datetime(st).expect("valid zip DateTime");
            let (dos_time, dos_date) = unix_secs_to_dos_datetime(secs);
            assert_eq!(dos_time, zdt.timepart(), "time mismatch for secs={}", secs);
            assert_eq!(dos_date, zdt.datepart(), "date mismatch for secs={}", secs);
        }
    }

    #[test]
    fn test_create_archive_from_scan_parity_and_operation_id() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let folder = dir.path().join("ParityFolder");
        std::fs::create_dir(folder.join("sub").parent().unwrap())?;
        std::fs::create_dir(folder.join("sub"))?;
        std::fs::write(folder.join("a.txt"), b"alpha")?;
        std::fs::write(folder.join("sub/b_unicode_\u{3042}.txt"), b"beta")?;

        let options = ZipOptions {
            predict_ext: false,
            keep_mtime: true,
            ..Default::default()
        };

        let res1 = create_archive(
            std::slice::from_ref(&folder),
            Some("ViaDirect"),
            &options,
            None,
            None,
        )?;

        let scan = scan_sources(std::slice::from_ref(&folder), options.predict_ext)?;
        let (tx, rx) = crossbeam_channel::unbounded::<ProgressUpdate>();
        let res2 = create_archive_from_scan_with_id(
            &[folder],
            scan,
            Some("ViaScan"),
            &options,
            None,
            Some(tx),
            Some("batch-op-42"),
        )?;

        assert_eq!(res1.files_archived, res2.files_archived);
        assert_eq!(res1.bytes_written, res2.bytes_written);
        assert_eq!(res1.total_files, res2.total_files);

        let updates: Vec<_> = rx.try_iter().collect();
        assert!(!updates.is_empty());
        assert!(updates.iter().all(|u| u.operation_id == "batch-op-42"));

        let mut z1 = zip::ZipArchive::new(File::open(&res1.output_path)?)?;
        let mut z2 = zip::ZipArchive::new(File::open(&res2.output_path)?)?;
        assert_eq!(z1.len(), z2.len());
        for i in 0..z1.len() {
            let mut f1 = z1.by_index(i)?;
            let mut f2 = z2.by_index(i)?;
            assert_eq!(f1.name()?, f2.name()?);
            assert_eq!(f1.crc32(), f2.crc32());
            assert_eq!(f1.size(), f2.size());
            assert_eq!(f1.is_dir(), f2.is_dir());
            let mut b1 = Vec::new();
            let mut b2 = Vec::new();
            f1.read_to_end(&mut b1)?;
            f2.read_to_end(&mut b2)?;
            assert_eq!(b1, b2);
        }
        Ok(())
    }

    #[test]
    fn test_zip64_over_4_1_gib_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let folder = dir.path().join("BigZip64");
        std::fs::create_dir(&folder)?;

        // > 4.1 GiB sparse file (0xFFFF_FFFF = 4_294_967_295)
        let big_size: u64 = 4_402_341_478; // ~4.10 GiB
        let big_path = folder.join("huge_sparse.bin");
        {
            let f = File::create(&big_path)?;
            #[cfg(windows)]
            {
                use std::os::windows::io::AsRawHandle;
                use windows_sys::Win32::Foundation::HANDLE;
                #[link(name = "kernel32")]
                unsafe extern "system" {
                    fn DeviceIoControl(
                        hDevice: HANDLE,
                        dwIoControlCode: u32,
                        lpInBuffer: *const std::ffi::c_void,
                        nInBufferSize: u32,
                        lpOutBuffer: *mut std::ffi::c_void,
                        nOutBufferSize: u32,
                        lpBytesReturned: *mut u32,
                        lpOverlapped: *mut std::ffi::c_void,
                    ) -> i32;
                }
                // FSCTL_SET_SPARSE = 0x000900C4
                const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
                let mut bytes_returned: u32 = 0;
                unsafe {
                    let _ = DeviceIoControl(
                        f.as_raw_handle() as HANDLE,
                        FSCTL_SET_SPARSE,
                        std::ptr::null(),
                        0,
                        std::ptr::null_mut(),
                        0,
                        &mut bytes_returned,
                        std::ptr::null_mut(),
                    );
                }
            }
            f.set_len(big_size)?;
        }

        // Second file whose local header offset is > 4 GiB, testing CDFH offset-only ZIP64 extra field.
        let tail_path = folder.join("tail_past_4gib.txt");
        std::fs::write(&tail_path, b"past-4gib-payload")?;

        let options = ZipOptions {
            predict_ext: false,
            keep_mtime: false,
            ..Default::default()
        };

        let result = create_archive(&[folder], Some("Big64"), &options, None, None)?;
        assert_eq!(result.files_archived, 2);
        assert_eq!(result.bytes_written, big_size + 17);

        let zip_file = File::open(&result.output_path)?;
        let mut archive = zip::ZipArchive::new(zip_file)?;
        assert_eq!(archive.len(), 2);

        {
            let entry_big = archive.by_name("huge_sparse.bin")?;
            assert_eq!(entry_big.size(), big_size);
        }
        {
            let mut entry_tail = archive.by_name("tail_past_4gib.txt")?;
            assert_eq!(entry_tail.size(), 17);
            let mut contents = String::new();
            entry_tail.read_to_string(&mut contents)?;
            assert_eq!(contents, "past-4gib-payload");
        }
        Ok(())
    }

    #[test]
    fn test_zip64_over_65535_entries() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let sample_file = dir.path().join("tiny.txt");
        std::fs::write(&sample_file, b"ok")?;

        let total_entries = 65_540usize;
        let mut entries = Vec::with_capacity(total_entries);
        for i in 0..total_entries {
            entries.push(DiscoveredEntry {
                disk_path: sample_file.clone(),
                archive_path: format!("batch/{:05}.txt", i),
                is_dir: false,
                size: 2,
                modified: None,
            });
        }

        let scan = PreScanResult {
            entries,
            total_bytes: (total_entries as u64) * 2,
            total_files: total_entries,
            total_dirs: 0,
            max_modified: None,
            predicted_extension: ArchiveExtension::Zip,
            selection_root: Some(dir.path().to_path_buf()),
        };

        let options = ZipOptions {
            predict_ext: false,
            keep_mtime: false,
            destination_dir: Some(dir.path().to_path_buf()),
            ..Default::default()
        };

        let result = create_archive_from_scan(
            &[sample_file],
            scan,
            Some("ManyEntries64"),
            &options,
            None,
            None,
        )?;
        assert_eq!(result.files_archived, total_entries);
        assert_eq!(result.bytes_written, (total_entries as u64) * 2);

        let mut archive = zip::ZipArchive::new(File::open(&result.output_path)?)?;
        assert_eq!(archive.len(), total_entries);

        let mut first_buf = String::new();
        archive.by_index(0)?.read_to_string(&mut first_buf)?;
        assert_eq!(first_buf, "ok");

        let mut last_buf = String::new();
        archive.by_index(total_entries - 1)?.read_to_string(&mut last_buf)?;
        assert_eq!(last_buf, "ok");
        Ok(())
    }

    #[test]
    fn test_locked_file_skipped_cleanly() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let folder = dir.path().join("LockedTest");
        std::fs::create_dir(&folder)?;
        std::fs::write(folder.join("ok1.txt"), b"hello")?;
        std::fs::write(folder.join("ok2.txt"), b"world")?;

        #[cfg(windows)]
        let _lock = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .share_mode(0)
                .open(folder.join("exclusive.lock"))?
        };

        let options = ZipOptions {
            predict_ext: false,
            ..Default::default()
        };
        let res = create_archive(&[folder], Some("LockedSkip"), &options, None, None)?;
        assert_eq!(res.files_archived, 2);
        #[cfg(windows)]
        {
            assert_eq!(res.warnings.len(), 1);
            assert!(matches!(
                res.warnings[0],
                ArchiveWarning::FileReadSkipped { .. }
            ));
        }
        let archive = zip::ZipArchive::new(File::open(&res.output_path)?)?;
        assert_eq!(archive.len(), 2);
        Ok(())
    }

    #[test]
    fn test_mid_stream_cancellation_leaves_no_tmp_files() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let src_dir = dir.path().join("CancelSrc");
        let out_dir = dir.path().join("CancelOut");
        std::fs::create_dir_all(&src_dir)?;
        std::fs::create_dir_all(&out_dir)?;

        // Write enough data (>40ms throttle window) across multiple files so mid-stream progress fires.
        let chunk = vec![0x5Au8; 4 * 1024 * 1024];
        for i in 0..24 {
            std::fs::write(src_dir.join(format!("blob_{}.bin", i)), &chunk)?;
        }

        let token = CancellationToken::new();
        let token_clone = token.clone();
        let (tx, rx) = crossbeam_channel::unbounded::<ProgressUpdate>();

        let options = ZipOptions {
            predict_ext: false,
            destination_dir: Some(out_dir.clone()),
            max_threads: Some(2),
            ..Default::default()
        };

        let canceller = std::thread::spawn(move || {
            while let Ok(update) = rx.recv() {
                if update.stage == OperationStage::Archiving && update.bytes_processed > 0 {
                    token_clone.cancel();
                    break;
                }
            }
        });

        let res = create_archive(
            &[src_dir],
            Some("CancelledZip"),
            &options,
            Some(&token),
            Some(tx),
        );
        let _ = canceller.join();

        assert!(
            matches!(res, Err(ArchiveError::Cancelled)),
            "Expected Err(ArchiveError::Cancelled), got {:?}",
            res
        );
        let remaining: Vec<_> = std::fs::read_dir(&out_dir)?.collect();
        assert!(
            remaining.is_empty(),
            "Expected zero files (including .tmp) in output dir after cancellation, found {:?}",
            remaining.len()
        );
        Ok(())
    }

    #[test]
    fn test_streamed_rollback_leaves_valid_archive() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let target = dir.path().join("rollback.zip");
        let writer = AtomicFileWriter::new(&target)?;
        let mut zw = StoredZipWriter::new(writer, 2);

        zw.add_preread_file("before.txt", b"before", crc32fast::hash(b"before"), 0, 0x0021)?;
        let state = zw.begin_streamed_file("broken.bin", 4 * 1024 * 1024, 0, 0x0021)?;
        zw.write_streamed_chunk(&vec![0xAAu8; 2 * 1024 * 1024])?;
        zw.rollback_streamed_file(state)?;

        let (mut aw, truncate_len) = zw.finish()?;
        if let Some(len) = truncate_len {
            aw.set_len(len)?;
        }
        let final_path = aw.commit()?;

        let mut archive = zip::ZipArchive::new(File::open(&final_path)?)?;
        assert_eq!(archive.len(), 1);
        let mut s = String::new();
        archive.by_name("before.txt")?.read_to_string(&mut s)?;
        assert_eq!(s, "before");
        Ok(())
    }
}
