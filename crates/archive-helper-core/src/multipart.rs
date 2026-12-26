use crate::error::{ArchiveError, ArchiveWarning};
use crate::fs::{
    normalize_extended_path, open_resilient_read, safe_delete_file, strip_extended_prefix,
};
use crate::multi_extract::ArchiveFormat;
use crate::progress::{CancellationToken, OperationStage, SharedProgress};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const ZIP32_EOCD_SIG: u32 = 0x0605_4b50;
const ZIP64_EOCD_LOCATOR_SIG: u32 = 0x0706_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const CDFH_SIG: u32 = 0x0201_4b50;
const ZIP64_EXTRA_ID: u16 = 0x0001;
const U16_MAX_SENTINEL: u16 = 0xFFFF;
const U32_MAX_SENTINEL: u32 = 0xFFFF_FFFF;
const MAX_PATCHED_CD_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB safety cap

/// Multi-volume archive layout kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeKind {
    /// PKZIP split archive: `.z01`, `.z02`, ..., `.zip`.
    SplitZip,
    /// Raw byte-split archive: `<base>.001`, `<base>.002`, ...
    ByteSplit,
    /// Modern multipart RAR: `<base>.part1.rar`, `<base>.part01.rar`, ...
    RarPart,
    /// Legacy multipart RAR: `<base>.rar`, `<base>.r00`, `.r01`, ..., `.s00`, ...
    RarOld,
}

/// Result of resolving an archive path (base file or any chunk) to its entry volume and volume set.
#[derive(Debug, Clone)]
pub struct ResolvedArchive {
    /// Path used to open/identify the archive (`.zip`, `.001`, `.part01.rar`, `.rar`, or single file).
    pub entry_path: PathBuf,
    /// Ordered list of every volume belonging to this archive set.
    pub volumes: Vec<PathBuf>,
    /// True when the archive spans multiple volumes or was opened via a chunk extension.
    pub is_multipart: bool,
    /// Multi-volume layout kind, if recognized as part of a split set.
    pub kind: Option<VolumeKind>,
    /// Sanitized extraction folder stem without chunk/archive extensions.
    pub display_stem: String,
    /// Underlying archive format (for byte splits, derived from the stripped name or `.001` magic).
    pub inner_format: Option<ArchiveFormat>,
}

/// Contiguous byte range backed by one volume file on disk.
#[derive(Debug, Clone)]
pub struct VolumeSegment {
    pub path: PathBuf,
    pub start: u64,
    pub len: u64,
}

/// Shared metadata backing a seekable multi-volume stream (with optional tail overlay for split ZIP).
#[derive(Debug)]
struct MultiVolumeData {
    segments: Vec<VolumeSegment>,
    total_volume_bytes: u64,
    overlay: Option<Arc<[u8]>>,
}

/// A virtual `Read + Seek` reader that concatenates ordered volume files and optionally serves
/// an in-memory overlay appended at `total_volume_bytes` (used for patched split-ZIP central directories).
#[derive(Debug)]
pub struct MultiVolumeReader {
    data: Arc<MultiVolumeData>,
    pos: u64,
    open_disk: Option<(usize, File)>,
    open_disk_pos: u64,
}

impl MultiVolumeReader {
    pub fn from_paths(paths: &[PathBuf]) -> io::Result<Self> {
        let mut segments = Vec::with_capacity(paths.len());
        let mut offset = 0u64;
        for p in paths {
            let norm = normalize_extended_path(p);
            let len = std::fs::metadata(&norm)?.len();
            segments.push(VolumeSegment {
                path: norm,
                start: offset,
                len,
            });
            offset = offset.checked_add(len).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "Combined archive size overflows u64")
            })?;
        }
        Ok(Self {
            data: Arc::new(MultiVolumeData {
                segments,
                total_volume_bytes: offset,
                overlay: None,
            }),
            pos: 0,
            open_disk: None,
            open_disk_pos: 0,
        })
    }

    pub fn from_segments(
        segments: Vec<VolumeSegment>,
        total_volume_bytes: u64,
        overlay: Option<Arc<[u8]>>,
    ) -> Self {
        Self {
            data: Arc::new(MultiVolumeData {
                segments,
                total_volume_bytes,
                overlay,
            }),
            pos: 0,
            open_disk: None,
            open_disk_pos: 0,
        }
    }

    /// Creates a fresh cursor sharing the same immutable segment table without opening file handles.
    pub fn clone_handle(&self) -> Self {
        Self {
            data: Arc::clone(&self.data),
            pos: 0,
            open_disk: None,
            open_disk_pos: 0,
        }
    }

    #[inline]
    pub fn virtual_len(&self) -> u64 {
        let overlay_len = self.data.overlay.as_deref().map_or(0, |o| o.len() as u64);
        self.data.total_volume_bytes.saturating_add(overlay_len)
    }

    fn find_segment(&self, pos: u64) -> Option<usize> {
        if let Some((idx, _)) = &self.open_disk
            && let Some(seg) = self.data.segments.get(*idx)
            && pos >= seg.start
            && pos < seg.start + seg.len
        {
            return Some(*idx);
        }
        let idx = self
            .data
            .segments
            .partition_point(|seg| seg.start.saturating_add(seg.len) <= pos);
        if idx < self.data.segments.len() {
            Some(idx)
        } else {
            None
        }
    }
}

impl Read for MultiVolumeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }

        if self.pos >= self.data.total_volume_bytes {
            let Some(ref overlay) = self.data.overlay else {
                return Ok(0);
            };
            let rel = (self.pos - self.data.total_volume_bytes) as usize;
            if rel >= overlay.len() {
                return Ok(0);
            }
            let n = (overlay.len() - rel).min(buf.len());
            buf[..n].copy_from_slice(&overlay[rel..rel + n]);
            self.pos += n as u64;
            return Ok(n);
        }

        let Some(seg_idx) = self.find_segment(self.pos) else {
            return Ok(0);
        };
        let seg_start = self.data.segments[seg_idx].start;
        let seg_len = self.data.segments[seg_idx].len;
        let local_pos = self.pos - seg_start;
        let remaining_in_seg = seg_len - local_pos;
        if remaining_in_seg == 0 {
            return Ok(0);
        }

        let needs_open = !matches!(self.open_disk, Some((i, _)) if i == seg_idx);
        if needs_open {
            // Drop the previous handle before opening the next so we keep at most 1 FD open per reader.
            self.open_disk = None;
            let file = open_resilient_read(&self.data.segments[seg_idx].path)?;
            self.open_disk = Some((seg_idx, file));
            self.open_disk_pos = 0;
        }

        let file = &mut self.open_disk.as_mut().expect("opened above").1;
        if self.open_disk_pos != local_pos {
            file.seek(SeekFrom::Start(local_pos))?;
            self.open_disk_pos = local_pos;
        }

        let to_read = (buf.len() as u64).min(remaining_in_seg) as usize;
        let n = file.read(&mut buf[..to_read])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "Unexpected EOF reading volume '{}'",
                    strip_extended_prefix(&self.data.segments[seg_idx].path).display()
                ),
            ));
        }
        self.pos += n as u64;
        self.open_disk_pos += n as u64;
        Ok(n)
    }
}

impl Seek for MultiVolumeReader {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let new_pos = match style {
            SeekFrom::Start(off) => off,
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid seek to a negative or overflowing position",
                )
            })?,
            SeekFrom::End(delta) => {
                let end = self.virtual_len();
                end.checked_add_signed(delta).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "invalid seek to a negative or overflowing position",
                    )
                })?
            }
        };
        self.pos = new_pos;
        Ok(new_pos)
    }
}

/// Reader wrapper for either a single-file archive or a multi-volume virtual stream.
pub(crate) enum ZipSourceReader {
    Single(File),
    Multi(MultiVolumeReader),
}

impl Read for ZipSourceReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            ZipSourceReader::Single(f) => f.read(buf),
            ZipSourceReader::Multi(m) => m.read(buf),
        }
    }
}

impl Seek for ZipSourceReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match self {
            ZipSourceReader::Single(f) => f.seek(pos),
            ZipSourceReader::Multi(m) => m.seek(pos),
        }
    }
}

/// Prepared split-ZIP virtual stream and ordered disk volume list.
#[derive(Debug, Clone)]
pub struct PreparedSplitZip {
    pub volumes: Vec<PathBuf>,
    reader_template: Arc<MultiVolumeData>,
}

impl PreparedSplitZip {
    pub fn to_reader(&self) -> MultiVolumeReader {
        MultiVolumeReader {
            data: Arc::clone(&self.reader_template),
            pos: 0,
            open_disk: None,
            open_disk_pos: 0,
        }
    }
}

/// RAII guard for a temporary concatenated RAR file (used only for byte-split `.rar.001` sets).
pub(crate) struct TempArchiveGuard {
    pub(crate) path: PathBuf,
}

impl Drop for TempArchiveGuard {
    fn drop(&mut self) {
        let _ = safe_delete_file(&self.path, 5, Duration::from_millis(100));
        crate::journal::unregister_temp_file(&self.path);
    }
}

/// Parsed chunk filename components.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedChunkName {
    pub(crate) kind: VolumeKind,
    /// Original stem before the chunk extension (preserving case).
    pub(crate) base_stem: String,
    /// Parsed volume number (`.z01` -> 1, `.001` -> 1, `.part01.rar` -> 1, `.r00` -> 0).
    pub(crate) number: u64,
    /// Zero-padding digit width observed on the chunk extension.
    pub(crate) width: usize,
    /// For `RarOld`, the volume letter (`b'r'`, `b's'`, ..., `b'y'`).
    pub(crate) old_rar_letter: u8,
}

/// Parses known chunk extensions (`.z01`, `.001`, `.part01.rar`, `.r00`, etc.) from a filename.
pub(crate) fn parse_chunk_name(file_name: &str) -> Option<ParsedChunkName> {
    let lower = file_name.to_ascii_lowercase();

    // Modern multipart RAR: `<base>.part<digits>.rar`
    if let Some(stem_before_rar) = lower.strip_suffix(".rar")
        && let Some(part_pos) = stem_before_rar.rfind(".part")
    {
        let digits = &stem_before_rar[part_pos + 5..];
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && part_pos > 0 {
            if let Ok(num) = digits.parse::<u64>()
                && num >= 1
            {
                return Some(ParsedChunkName {
                    kind: VolumeKind::RarPart,
                    base_stem: file_name[..part_pos].to_string(),
                    number: num,
                    width: digits.len(),
                    old_rar_letter: 0,
                });
            }
        }
    }

    let (dot_pos, ext) = lower.rsplit_once('.').map(|(s, e)| (s.len(), e))?;
    if dot_pos == 0 || ext.is_empty() {
        return None;
    }

    // Split ZIP: `.z01`, `.z02`, ..., `.z99`, `.z100`, ...
    if let Some(digits) = ext.strip_prefix('z')
        && digits.len() >= 2
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        if let Ok(num) = digits.parse::<u64>()
            && num >= 1
        {
            return Some(ParsedChunkName {
                kind: VolumeKind::SplitZip,
                base_stem: file_name[..dot_pos].to_string(),
                number: num,
                width: digits.len(),
                old_rar_letter: 0,
            });
        }
    }

    // Raw byte-split: `.001`, `.002`, ..., `.999`, `.1000`, ...
    if ext.len() >= 3 && ext.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(num) = ext.parse::<u64>()
            && num >= 1
        {
            return Some(ParsedChunkName {
                kind: VolumeKind::ByteSplit,
                base_stem: file_name[..dot_pos].to_string(),
                number: num,
                width: ext.len(),
                old_rar_letter: 0,
            });
        }
    }

    // Legacy multipart RAR: `.r00`..`.r99`, `.r100`..., `.s00`..`.y99` (exclude `z` so `.z01` stays SplitZip).
    if ext.len() >= 3 {
        let letter = ext.as_bytes()[0];
        let digits = &ext[1..];
        if (b'r'..=b'y').contains(&letter) && digits.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(num) = digits.parse::<u64>() {
                return Some(ParsedChunkName {
                    kind: VolumeKind::RarOld,
                    base_stem: file_name[..dot_pos].to_string(),
                    number: num,
                    width: digits.len(),
                    old_rar_letter: letter,
                });
            }
        }
    }

    None
}

/// Checks if a filename matches a known archive extension (ignoring magic bytes).
fn detect_format_by_extension_only(name: &str) -> Option<ArchiveFormat> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        return Some(ArchiveFormat::TarGz);
    }
    if lower.ends_with(".tar.bz2") || lower.ends_with(".tbz2") || lower.ends_with(".tbz") {
        return Some(ArchiveFormat::TarBz2);
    }
    if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
        return Some(ArchiveFormat::TarXz);
    }
    if lower.ends_with(".tar.zst") || lower.ends_with(".tzst") {
        return Some(ArchiveFormat::TarZst);
    }
    let (_, ext) = lower.rsplit_once('.')?;
    match ext {
        "zip" | "osz" | "osk" | "qp" | "qs" => Some(ArchiveFormat::Zip),
        "rar" => Some(ArchiveFormat::Rar),
        "7z" => Some(ArchiveFormat::SevenZ),
        "tar" => Some(ArchiveFormat::Tar),
        "gz" => Some(ArchiveFormat::Gz),
        "bz2" => Some(ArchiveFormat::Bz2),
        "xz" => Some(ArchiveFormat::Xz),
        "zst" => Some(ArchiveFormat::Zst),
        _ => None,
    }
}

/// Detects the format of a chunked archive (without requiring the user to point at the base volume).
pub(crate) fn detect_chunk_archive_format(path: &Path) -> Option<ArchiveFormat> {
    let name = path.file_name()?.to_str()?;
    let parsed = parse_chunk_name(name)?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    match parsed.kind {
        VolumeKind::SplitZip => Some(ArchiveFormat::Zip),
        VolumeKind::RarPart => Some(ArchiveFormat::Rar),
        VolumeKind::RarOld => {
            // Avoid claiming arbitrary `.r01` data files unless a sibling `.rar` is actually a RAR
            // or a sibling `.r00` exists alongside it.
            let rar_name = format!("{}.rar", parsed.base_stem);
            if let Some(rar_path) = find_sibling_ci(parent, &rar_name, None) {
                if crate::multi_extract::detect_format_by_magic(&rar_path) == Some(ArchiveFormat::Rar) {
                    return Some(ArchiveFormat::Rar);
                }
            }
            let r00_name = format!("{}.r00", parsed.base_stem);
            if find_sibling_ci(parent, &r00_name, None).is_some()
                || crate::multi_extract::detect_format_by_magic(path) == Some(ArchiveFormat::Rar)
            {
                return Some(ArchiveFormat::Rar);
            }
            None
        }
        VolumeKind::ByteSplit => {
            if let Some(fmt) = detect_format_by_extension_only(&parsed.base_stem) {
                return Some(fmt);
            }
            // Bare `<name>.001` / `<name>.002`: inspect magic bytes on volume 1 (or this file).
            let first_name = format!("{}.{:0width$}", parsed.base_stem, 1, width = parsed.width);
            let probe = find_sibling_ci(parent, &first_name, None).unwrap_or_else(|| path.to_path_buf());
            crate::multi_extract::detect_format_by_magic(&probe)
        }
    }
}

/// Computes the sanitized display folder stem for a path (stripping chunk + compound archive extensions).
pub(crate) fn clean_stem_for_name(file_name: &str, fmt: Option<ArchiveFormat>) -> String {
    let base = match parse_chunk_name(file_name) {
        Some(parsed) => parsed.base_stem,
        None => file_name.to_string(),
    };
    let effective_fmt = fmt.or_else(|| detect_format_by_extension_only(&base));
    let lower = base.to_ascii_lowercase();
    let raw = match effective_fmt {
        Some(ArchiveFormat::TarGz) if lower.ends_with(".tar.gz") => &base[..base.len() - 7],
        Some(ArchiveFormat::TarBz2) if lower.ends_with(".tar.bz2") => &base[..base.len() - 8],
        Some(ArchiveFormat::TarXz) if lower.ends_with(".tar.xz") => &base[..base.len() - 7],
        Some(ArchiveFormat::TarZst) if lower.ends_with(".tar.zst") => &base[..base.len() - 8],
        Some(ArchiveFormat::TarBz2) if lower.ends_with(".tbz2") => &base[..base.len() - 5],
        _ => match detect_format_by_extension_only(&base) {
            Some(_) => Path::new(&base)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&base),
            None => &base,
        },
    };
    crate::extract::sanitize_folder_stem(raw)
}

fn read_dir_ci_map(dir: &Path) -> HashMap<String, PathBuf> {
    let mut map = HashMap::new();
    let norm = normalize_extended_path(dir);
    let Ok(entries) = std::fs::read_dir(&norm) else {
        return map;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            map.insert(name.to_ascii_lowercase(), p);
        }
    }
    map
}

fn find_sibling_ci(
    dir: &Path,
    candidate_name: &str,
    dir_map: Option<&HashMap<String, PathBuf>>,
) -> Option<PathBuf> {
    let direct = normalize_extended_path(&dir.join(candidate_name));
    if direct.is_file() {
        return Some(direct);
    }
    if let Some(map) = dir_map {
        return map.get(&candidate_name.to_ascii_lowercase()).cloned();
    }
    let norm = normalize_extended_path(dir);
    let lower_target = candidate_name.to_ascii_lowercase();
    let entries = std::fs::read_dir(&norm).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if let Some(name) = p.file_name().and_then(|n| n.to_str())
            && name.eq_ignore_ascii_case(&lower_target)
            && p.is_file()
        {
            return Some(p);
        }
    }
    None
}

/// Resolves a chunk path syntactically to its expected entry volume path (for deduplication).
/// If `path` is not a chunk extension, returns `normalize_extended_path(path)`.
pub fn resolve_archive_entry_path(path: &Path) -> PathBuf {
    let norm = normalize_extended_path(path);
    let Some(name) = norm.file_name().and_then(|n| n.to_str()) else {
        return norm;
    };
    let parent = norm.parent().unwrap_or_else(|| Path::new("."));
    let Some(parsed) = parse_chunk_name(name) else {
        return norm;
    };
    match parsed.kind {
        VolumeKind::SplitZip => {
            let entry_name = format!("{}.zip", parsed.base_stem);
            find_sibling_ci(parent, &entry_name, None)
                .unwrap_or_else(|| parent.join(entry_name))
        }
        VolumeKind::ByteSplit => {
            let entry_name = format!("{}.{:0width$}", parsed.base_stem, 1, width = parsed.width);
            find_sibling_ci(parent, &entry_name, None)
                .unwrap_or_else(|| parent.join(entry_name))
        }
        VolumeKind::RarPart => {
            let entry_name = format!(
                "{}.part{:0width$}.rar",
                parsed.base_stem,
                1,
                width = parsed.width
            );
            find_sibling_ci(parent, &entry_name, None)
                .unwrap_or_else(|| parent.join(entry_name))
        }
        VolumeKind::RarOld => {
            let entry_name = format!("{}.rar", parsed.base_stem);
            find_sibling_ci(parent, &entry_name, None)
                .unwrap_or_else(|| parent.join(entry_name))
        }
    }
}

/// Computes a stable deduplication key so dragging multiple chunks (e.g. `.z01` + `.zip`)
/// collapses into a single archive operation.
pub fn canonical_archive_key(path: &Path) -> PathBuf {
    let entry = strip_extended_prefix(&resolve_archive_entry_path(path));
    #[cfg(windows)]
    {
        PathBuf::from(entry.to_string_lossy().to_ascii_lowercase())
    }
    #[cfg(not(windows))]
    {
        entry
    }
}

/// Deduplicates a list of archive/chunk paths belonging to the same split archive set.
///
/// When the resolved entry volume exists on disk, it replaces any chunk path so the GUI and CLI
/// always show and open the canonical entry volume. If the entry volume is missing, the first
/// dropped chunk path is preserved so error messages reference the file the user actually dragged.
pub fn deduplicate_archive_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen: HashMap<PathBuf, usize> = HashMap::with_capacity(paths.len());
    let mut out: Vec<PathBuf> = Vec::with_capacity(paths.len());
    for p in paths {
        let entry = resolve_archive_entry_path(p);
        let entry_clean = strip_extended_prefix(&entry);
        let key = {
            #[cfg(windows)]
            {
                PathBuf::from(entry_clean.to_string_lossy().to_ascii_lowercase())
            }
            #[cfg(not(windows))]
            {
                entry_clean.clone()
            }
        };
        let preferred = if entry.is_file() {
            entry_clean
        } else {
            strip_extended_prefix(p)
        };
        if let Some(&idx) = seen.get(&key) {
            // Upgrade placeholder chunk to entry path if later item exists on disk as entry.
            if entry.is_file() {
                out[idx] = preferred;
            }
        } else {
            seen.insert(key, out.len());
            out.push(preferred);
        }
    }
    out
}

/// Sums the file sizes of every volume in `volumes` (ignoring missing/unreadable entries).
pub fn sum_volume_sizes(volumes: &[PathBuf]) -> u64 {
    volumes
        .iter()
        .filter_map(|p| std::fs::metadata(normalize_extended_path(p)).ok())
        .map(|m| m.len())
        .fold(0u64, u64::saturating_add)
}

/// Returns the combined on-disk size of all volumes belonging to `path` (single file or split set).
pub fn archive_total_size(path: &Path) -> u64 {
    let fallback = std::fs::metadata(normalize_extended_path(path))
        .map(|m| m.len())
        .unwrap_or(0);
    let Ok(resolved) = resolve_archive(path) else {
        return fallback;
    };
    if matches!(resolved.kind, Some(VolumeKind::SplitZip))
        || (resolved.kind.is_none() && resolved.inner_format == Some(ArchiveFormat::Zip))
    {
        if let Ok(Some(prepared)) = prepare_split_zip(&resolved.entry_path) {
            return sum_volume_sizes(&prepared.volumes);
        }
    }
    if resolved.volumes.is_empty() {
        fallback
    } else {
        sum_volume_sizes(&resolved.volumes)
    }
}

/// Deletes every volume in `volumes`, collecting non-fatal warnings for any locked/failed file.
pub(crate) fn delete_volumes(volumes: &[PathBuf]) -> Vec<ArchiveWarning> {
    let mut warnings = Vec::new();
    for vol in volumes {
        if let Err(e) = safe_delete_file(vol, 5, Duration::from_millis(150)) {
            let warn = ArchiveWarning::DeletionFailed {
                path: strip_extended_prefix(vol),
                reason: e.to_string(),
            };
            tracing::warn!("{}", warn);
            warnings.push(warn);
        }
    }
    warnings
}

fn discover_byte_split_volumes(parent: &Path, base_stem: &str, width: usize) -> Result<Vec<PathBuf>, ArchiveError> {
    let dir_map = read_dir_ci_map(parent);
    let prefix = format!("{}.", base_stem.to_ascii_lowercase());
    let mut found: Vec<(u64, PathBuf)> = Vec::new();
    for (lower_name, full_path) in &dir_map {
        let Some(rest) = lower_name.strip_prefix(&prefix) else {
            continue;
        };
        if rest.len() >= 3 && rest.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(num) = rest.parse::<u64>()
                && num >= 1
                && full_path.is_file()
            {
                found.push((num, full_path.clone()));
            }
        }
    }
    found.sort_by_key(|(n, _)| *n);
    found.dedup_by_key(|(n, _)| *n);

    let first_expected = format!("{base_stem}.{:0width$}", 1, width = width);
    if found.is_empty() || found[0].0 != 1 {
        return Err(ArchiveError::Other(format!(
            "Missing split archive volume: {first_expected}"
        )));
    }

    let max_num = found.last().expect("non-empty").0;
    let present: std::collections::HashSet<u64> = found.iter().map(|(n, _)| *n).collect();
    let mut missing = Vec::new();
    let mut n = 1u64;
    while n <= max_num {
        if !present.contains(&n) {
            missing.push(format!("{base_stem}.{:0width$}", n, width = width));
            if missing.len() >= 5 {
                break;
            }
        }
        n += 1;
    }
    if !missing.is_empty() {
        return Err(ArchiveError::Other(format!(
            "Missing split archive volume(s): {}",
            missing.join(", ")
        )));
    }

    Ok(found.into_iter().map(|(_, p)| p).collect())
}

fn discover_rar_part_volumes(
    parent: &Path,
    base_stem: &str,
    hint_width: usize,
) -> Result<(Vec<PathBuf>, bool), ArchiveError> {
    let dir_map = read_dir_ci_map(parent);
    let prefix = format!("{}.part", base_stem.to_ascii_lowercase());
    let mut found: Vec<(u64, usize, PathBuf)> = Vec::new();
    for (lower_name, full_path) in &dir_map {
        let Some(without_rar) = lower_name.strip_suffix(".rar") else {
            continue;
        };
        let Some(digits) = without_rar.strip_prefix(&prefix) else {
            continue;
        };
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(num) = digits.parse::<u64>()
                && num >= 1
                && full_path.is_file()
            {
                found.push((num, digits.len(), full_path.clone()));
            }
        }
    }
    found.sort_by_key(|(n, _, _)| *n);
    found.dedup_by_key(|(n, _, _)| *n);

    if found.is_empty() || found[0].0 != 1 {
        let missing_name = format!("{base_stem}.part{:0width$}.rar", 1, width = hint_width);
        return Err(ArchiveError::Other(format!(
            "Missing RAR volume: {missing_name}"
        )));
    }

    let width = found[0].1;
    let max_num = found.last().expect("non-empty").0;
    let present: std::collections::HashSet<u64> = found.iter().map(|(n, _, _)| *n).collect();
    let mut missing = Vec::new();
    for n in 1..=max_num {
        if !present.contains(&n) {
            missing.push(format!("{base_stem}.part{:0width$}.rar", n, width = width));
            if missing.len() >= 5 {
                break;
            }
        }
    }
    if !missing.is_empty() {
        return Err(ArchiveError::Other(format!(
            "Missing RAR volume(s): {}",
            missing.join(", ")
        )));
    }

    let is_multi = found.len() > 1;
    let paths = found.into_iter().map(|(_, _, p)| p).collect();
    Ok((paths, is_multi))
}

fn old_rar_vol_index(letter: u8, num: u64) -> Option<u64> {
    if !(b'r'..=b'y').contains(&letter) {
        return None;
    }
    if letter == b'r' {
        Some(num)
    } else {
        // After `.r00`..`.r99`, old RAR advances to `.s00`..`.s99`, `.t00`..`.t99`, etc.
        let band = u64::from(letter - b'r');
        band.checked_mul(100)?.checked_add(num)
    }
}

fn format_old_rar_vol_name(base_stem: &str, idx: u64) -> String {
    let letter = (b'r' + (idx / 100).min(7) as u8) as char;
    let num = if idx >= 800 {
        idx - 700
    } else {
        idx % 100
    };
    format!("{base_stem}.{letter}{num:02}")
}

fn discover_rar_old_volumes(parent: &Path, base_stem: &str) -> Result<Option<Vec<PathBuf>>, ArchiveError> {
    let dir_map = read_dir_ci_map(parent);
    let rar_name = format!("{base_stem}.rar");
    let entry = dir_map.get(&rar_name.to_ascii_lowercase()).cloned();

    let prefix = format!("{}.", base_stem.to_ascii_lowercase());
    let mut extras: Vec<(u64, PathBuf)> = Vec::new();
    for (lower_name, full_path) in &dir_map {
        let Some(ext) = lower_name.strip_prefix(&prefix) else {
            continue;
        };
        if ext.len() >= 3 {
            let letter = ext.as_bytes()[0];
            let digits = &ext[1..];
            if (b'r'..=b'y').contains(&letter)
                && digits.bytes().all(|b| b.is_ascii_digit())
                && full_path.is_file()
                && let Ok(num) = digits.parse::<u64>()
                && let Some(idx) = old_rar_vol_index(letter, num)
            {
                extras.push((idx, full_path.clone()));
            }
        }
    }
    extras.sort_by_key(|(idx, _)| *idx);
    extras.dedup_by_key(|(idx, _)| *idx);

    if extras.is_empty() {
        return Ok(None);
    }

    let Some(entry_path) = entry else {
        return Err(ArchiveError::Other(format!(
            "Missing RAR volume: {rar_name}"
        )));
    };

    let max_idx = extras.last().expect("non-empty").0;
    let present: std::collections::HashSet<u64> = extras.iter().map(|(i, _)| *i).collect();
    let mut missing = Vec::new();
    for idx in 0..=max_idx {
        if !present.contains(&idx) {
            missing.push(format_old_rar_vol_name(base_stem, idx));
            if missing.len() >= 5 {
                break;
            }
        }
    }
    if !missing.is_empty() {
        return Err(ArchiveError::Other(format!(
            "Missing RAR volume(s): {}",
            missing.join(", ")
        )));
    }

    let mut volumes = Vec::with_capacity(extras.len() + 1);
    volumes.push(entry_path);
    volumes.extend(extras.into_iter().map(|(_, p)| p));
    Ok(Some(volumes))
}

/// Resolves any archive or chunk path to its entry volume, ordered volume list, and clean stem.
/// Validates missing base/intermediate volumes for `.001`, `.partXX.rar`, and legacy `.rXX` sets.
/// Split ZIP disk completeness is validated by `prepare_split_zip` using the authoritative EOCD count.
pub fn resolve_archive(path: &Path) -> Result<ResolvedArchive, ArchiveError> {
    let norm = normalize_extended_path(path);
    let file_name = norm
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| ArchiveError::SourceNotFound(strip_extended_prefix(&norm)))?;
    let parent = norm.parent().unwrap_or_else(|| Path::new("."));

    if let Some(parsed) = parse_chunk_name(file_name) {
        match parsed.kind {
            VolumeKind::SplitZip => {
                let zip_name = format!("{}.zip", parsed.base_stem);
                let Some(entry_path) = find_sibling_ci(parent, &zip_name, None) else {
                    return Err(ArchiveError::Other(format!(
                        "Missing split ZIP volume: {zip_name} (required for '{file_name}')"
                    )));
                };
                let display_stem = clean_stem_for_name(&parsed.base_stem, Some(ArchiveFormat::Zip));
                return Ok(ResolvedArchive {
                    entry_path,
                    volumes: Vec::new(), // populated authoritatively by prepare_split_zip
                    is_multipart: true,
                    kind: Some(VolumeKind::SplitZip),
                    display_stem,
                    inner_format: Some(ArchiveFormat::Zip),
                });
            }
            VolumeKind::ByteSplit => {
                let volumes = discover_byte_split_volumes(parent, &parsed.base_stem, parsed.width)?;
                let entry_path = volumes[0].clone();
                let inner_format = detect_format_by_extension_only(&parsed.base_stem)
                    .or_else(|| crate::multi_extract::detect_format_by_magic(&entry_path));
                let display_stem = clean_stem_for_name(&parsed.base_stem, inner_format);
                return Ok(ResolvedArchive {
                    entry_path,
                    is_multipart: volumes.len() > 1,
                    volumes,
                    kind: Some(VolumeKind::ByteSplit),
                    display_stem,
                    inner_format,
                });
            }
            VolumeKind::RarPart => {
                let (volumes, is_multi) =
                    discover_rar_part_volumes(parent, &parsed.base_stem, parsed.width)?;
                let entry_path = volumes[0].clone();
                let display_stem = clean_stem_for_name(&parsed.base_stem, Some(ArchiveFormat::Rar));
                return Ok(ResolvedArchive {
                    entry_path,
                    volumes,
                    is_multipart: is_multi,
                    kind: Some(VolumeKind::RarPart),
                    display_stem,
                    inner_format: Some(ArchiveFormat::Rar),
                });
            }
            VolumeKind::RarOld => {
                let Some(volumes) = discover_rar_old_volumes(parent, &parsed.base_stem)? else {
                    let rar_name = format!("{}.rar", parsed.base_stem);
                    return Err(ArchiveError::Other(format!(
                        "Missing RAR volume: {rar_name} (required for '{file_name}')"
                    )));
                };
                let entry_path = volumes[0].clone();
                let display_stem = clean_stem_for_name(&parsed.base_stem, Some(ArchiveFormat::Rar));
                return Ok(ResolvedArchive {
                    entry_path,
                    volumes,
                    is_multipart: true,
                    kind: Some(VolumeKind::RarOld),
                    display_stem,
                    inner_format: Some(ArchiveFormat::Rar),
                });
            }
        }
    }

    if !norm.is_file() {
        return Err(ArchiveError::SourceNotFound(strip_extended_prefix(&norm)));
    }

    let fmt = crate::multi_extract::detect_archive_format(&norm);
    // Check legacy multipart RAR when the user drops the base `.rar` file directly.
    if fmt == Some(ArchiveFormat::Rar)
        && file_name.to_ascii_lowercase().ends_with(".rar")
        && let Some(base_stem) = file_name.get(..file_name.len() - 4)
        && let Some(volumes) = discover_rar_old_volumes(parent, base_stem)?
    {
        let entry_path = volumes[0].clone();
        let display_stem = clean_stem_for_name(base_stem, Some(ArchiveFormat::Rar));
        return Ok(ResolvedArchive {
            entry_path,
            volumes,
            is_multipart: true,
            kind: Some(VolumeKind::RarOld),
            display_stem,
            inner_format: Some(ArchiveFormat::Rar),
        });
    }

    let display_stem = clean_stem_for_name(file_name, fmt);
    Ok(ResolvedArchive {
        entry_path: norm.clone(),
        volumes: vec![norm],
        is_multipart: false,
        kind: None,
        display_stem,
        inner_format: fmt,
    })
}

/// Concatenates byte-split RAR volumes into a temporary file (registered in the crash journal).
pub(crate) fn materialize_byte_split_to_temp(
    volumes: &[PathBuf],
    cancellation: Option<&CancellationToken>,
    progress: Option<&SharedProgress>,
) -> Result<TempArchiveGuard, ArchiveError> {
    let first = &volumes[0];
    let parent = first.parent().unwrap_or_else(|| Path::new("."));
    let temp_name = format!(
        ".archive-helper-multipart-{}.tmp.rar",
        fastrand::u64(..)
    );
    let temp_path = parent.join(temp_name);
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)?;
    crate::journal::register_temp_file(&temp_path);
    let guard = TempArchiveGuard {
        path: temp_path.clone(),
    };

    let mut buf = vec![0u8; 4 * 1024 * 1024];
    for vol in volumes {
        let mut f = open_resilient_read(vol)?;
        let vol_label = vol
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        loop {
            if let Some(tok) = cancellation {
                tok.check_cancelled()?;
            }
            let n = match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(ArchiveError::Io(e)),
            };
            out.write_all(&buf[..n])?;
            if let Some(p) = progress {
                p.add_bytes_and_report_lazy(n as u64, OperationStage::Scanning, || {
                    Some(vol_label.clone())
                });
            }
        }
    }
    out.flush()?;
    drop(out);
    Ok(guard)
}

// ---------------------------------------------------------------------------
// Split ZIP (`.z01`, `.z02`, ..., `.zip`) header parsing & offset patching
// ---------------------------------------------------------------------------

struct ParsedEocd {
    disk_number: u32,
    cd_disk: u32,
    num_entries: u64,
    cd_size: u64,
    cd_offset: u64,
    comment: Vec<u8>,
    locator64_num_disks: Option<u32>,
}

fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

fn parse_zip_eocd_from_last_disk(file: &mut File, file_len: u64) -> Result<ParsedEocd, ArchiveError> {
    if file_len < 22 {
        return Err(ArchiveError::Other("File is too small to be a valid ZIP archive".into()));
    }
    let read_len = file_len.min(65535 + 22 + 20) as usize;
    let tail_start = file_len - read_len as u64;
    file.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0u8; read_len];
    file.read_exact(&mut tail)?;

    let eocd_sig_bytes = ZIP32_EOCD_SIG.to_le_bytes();
    let mut found_rel: Option<usize> = None;
    let mut pos = tail.len().saturating_sub(22);
    loop {
        if tail[pos..pos + 4] == eocd_sig_bytes {
            let comment_len = read_u16_le(&tail, pos + 20) as usize;
            if pos + 22 + comment_len == tail.len() {
                found_rel = Some(pos);
                break;
            }
        }
        if pos == 0 {
            break;
        }
        pos -= 1;
    }

    let Some(eocd_rel) = found_rel else {
        return Err(ArchiveError::Other("Could not find ZIP End of Central Directory record".into()));
    };
    let eocd_abs = tail_start + eocd_rel as u64;
    let disk16 = read_u16_le(&tail, eocd_rel + 4);
    let cd_disk16 = read_u16_le(&tail, eocd_rel + 6);
    let entries16 = read_u16_le(&tail, eocd_rel + 10);
    let cd_size32 = read_u32_le(&tail, eocd_rel + 12);
    let cd_offset32 = read_u32_le(&tail, eocd_rel + 16);
    let comment_len = read_u16_le(&tail, eocd_rel + 20) as usize;
    let comment = tail[eocd_rel + 22..eocd_rel + 22 + comment_len].to_vec();

    let maybe_zip64 = disk16 == U16_MAX_SENTINEL
        || cd_disk16 == U16_MAX_SENTINEL
        || entries16 == U16_MAX_SENTINEL
        || cd_size32 == U32_MAX_SENTINEL
        || cd_offset32 == U32_MAX_SENTINEL;

    if maybe_zip64 && eocd_abs >= 20 {
        let mut loc = [0u8; 20];
        file.seek(SeekFrom::Start(eocd_abs - 20))?;
        if file.read_exact(&mut loc).is_ok() && read_u32_le(&loc, 0) == ZIP64_EOCD_LOCATOR_SIG {
            let eocd64_disk = read_u32_le(&loc, 4);
            let eocd64_off = read_u64_le(&loc, 8);
            let num_disks = read_u32_le(&loc, 16);
            // EOCD64 sits on the final disk in PKZIP split archives.
            if eocd64_off.saturating_add(56) <= eocd_abs - 20 {
                let mut e64 = [0u8; 56];
                file.seek(SeekFrom::Start(eocd64_off))?;
                if file.read_exact(&mut e64).is_ok() && read_u32_le(&e64, 0) == ZIP64_EOCD_SIG {
                    let disk_number = read_u32_le(&e64, 16);
                    let cd_disk = read_u32_le(&e64, 20);
                    let num_entries = read_u64_le(&e64, 32);
                    let cd_size = read_u64_le(&e64, 40);
                    let cd_offset = read_u64_le(&e64, 48);
                    return Ok(ParsedEocd {
                        disk_number: disk_number.max(eocd64_disk),
                        cd_disk,
                        num_entries,
                        cd_size,
                        cd_offset,
                        comment,
                        locator64_num_disks: Some(num_disks),
                    });
                }
            }
        }
    }

    Ok(ParsedEocd {
        disk_number: u32::from(disk16),
        cd_disk: u32::from(cd_disk16),
        num_entries: u64::from(entries16),
        cd_size: u64::from(cd_size32),
        cd_offset: u64::from(cd_offset32),
        comment,
        locator64_num_disks: None,
    })
}

fn patch_split_zip_cd(
    cd_buf: &[u8],
    num_entries: u64,
    segments: &[VolumeSegment],
) -> Result<(Vec<u8>, bool), ArchiveError> {
    let mut out = Vec::with_capacity(cd_buf.len().saturating_add(num_entries.min(100_000) as usize * 12));
    let mut pos = 0usize;
    let mut parsed_count = 0u64;
    let mut any_zip64 = false;

    while parsed_count < num_entries {
        if pos + 46 > cd_buf.len() {
            return Err(ArchiveError::Other(
                "Truncated Central Directory header in split ZIP".into(),
            ));
        }
        let sig = read_u32_le(cd_buf, pos);
        if sig != CDFH_SIG {
            return Err(ArchiveError::Other(format!(
                "Invalid Central Directory signature {sig:#010x} in split ZIP"
            )));
        }

        let mut cdfh = [0u8; 46];
        cdfh.copy_from_slice(&cd_buf[pos..pos + 46]);
        let version_needed = read_u16_le(&cdfh, 6);
        let comp32 = read_u32_le(&cdfh, 20);
        let uncomp32 = read_u32_le(&cdfh, 24);
        let name_len = read_u16_le(&cdfh, 28) as usize;
        let extra_len = read_u16_le(&cdfh, 30) as usize;
        let comment_len = read_u16_le(&cdfh, 32) as usize;
        let disk16 = read_u16_le(&cdfh, 34);
        let offset32 = read_u32_le(&cdfh, 42);

        let name_start = pos + 46;
        let extra_start = name_start + name_len;
        let comment_start = extra_start + extra_len;
        let next_pos = comment_start + comment_len;
        if next_pos > cd_buf.len() {
            return Err(ArchiveError::Other(
                "Truncated Central Directory entry in split ZIP".into(),
            ));
        }

        let name_slice = &cd_buf[name_start..extra_start];
        let extra_slice = &cd_buf[extra_start..comment_start];
        let comment_slice = &cd_buf[comment_start..next_pos];

        let mut uncomp64: Option<u64> = None;
        let mut comp64: Option<u64> = None;
        let mut offset64: Option<u64> = None;
        let mut disk32: Option<u32> = None;
        let mut other_extra = Vec::new();

        let mut epos = 0usize;
        while epos + 4 <= extra_slice.len() {
            let id = read_u16_le(extra_slice, epos);
            let sz = read_u16_le(extra_slice, epos + 2) as usize;
            let dstart = epos + 4;
            let dend = dstart + sz;
            if dend > extra_slice.len() {
                break;
            }
            if id == ZIP64_EXTRA_ID {
                let mut zpos = dstart;
                if uncomp32 == U32_MAX_SENTINEL && zpos + 8 <= dend {
                    uncomp64 = Some(read_u64_le(extra_slice, zpos));
                    zpos += 8;
                }
                if comp32 == U32_MAX_SENTINEL && zpos + 8 <= dend {
                    comp64 = Some(read_u64_le(extra_slice, zpos));
                    zpos += 8;
                }
                if offset32 == U32_MAX_SENTINEL && zpos + 8 <= dend {
                    offset64 = Some(read_u64_le(extra_slice, zpos));
                    zpos += 8;
                }
                if disk16 == U16_MAX_SENTINEL && zpos + 4 <= dend {
                    disk32 = Some(read_u32_le(extra_slice, zpos));
                }
            } else {
                other_extra.extend_from_slice(&extra_slice[epos..dend]);
            }
            epos = dend;
        }

        let entry_disk = disk32.unwrap_or(u32::from(disk16)) as usize;
        let entry_rel_off = offset64.unwrap_or(u64::from(offset32));
        let Some(seg) = segments.get(entry_disk) else {
            return Err(ArchiveError::Other(format!(
                "Split ZIP entry references missing disk index {entry_disk} (archive has {} disk(s))",
                segments.len()
            )));
        };
        if entry_rel_off > seg.len {
            return Err(ArchiveError::Other(format!(
                "Split ZIP entry offset {entry_rel_off} exceeds disk {entry_disk} size {}",
                seg.len
            )));
        }
        let virtual_off = seg.start.checked_add(entry_rel_off).ok_or_else(|| {
            ArchiveError::Other("Split ZIP virtual offset overflows u64".into())
        })?;

        let need_offset64 = virtual_off >= u64::from(U32_MAX_SENTINEL);
        let z64_payload_len = (if uncomp64.is_some() { 8 } else { 0 })
            + (if comp64.is_some() { 8 } else { 0 })
            + (if need_offset64 { 8 } else { 0 });
        let z64_total_len = if z64_payload_len > 0 {
            any_zip64 = true;
            4 + z64_payload_len
        } else {
            0
        };

        let new_extra_len = u16::try_from(other_extra.len() + z64_total_len).map_err(|_| {
            ArchiveError::Other("Patched ZIP extra field exceeds 65535 bytes".into())
        })?;

        if z64_total_len > 0 && version_needed < 45 {
            cdfh[6..8].copy_from_slice(&45u16.to_le_bytes());
        }
        cdfh[30..32].copy_from_slice(&new_extra_len.to_le_bytes());
        // Single virtual disk: disk_number_start is always 0.
        cdfh[34..36].copy_from_slice(&0u16.to_le_bytes());
        let new_off32 = if need_offset64 {
            U32_MAX_SENTINEL
        } else {
            virtual_off as u32
        };
        cdfh[42..46].copy_from_slice(&new_off32.to_le_bytes());

        out.extend_from_slice(&cdfh);
        out.extend_from_slice(name_slice);
        out.extend_from_slice(&other_extra);
        if z64_total_len > 0 {
            out.extend_from_slice(&ZIP64_EXTRA_ID.to_le_bytes());
            out.extend_from_slice(&(z64_payload_len as u16).to_le_bytes());
            if let Some(u) = uncomp64 {
                out.extend_from_slice(&u.to_le_bytes());
            }
            if let Some(c) = comp64 {
                out.extend_from_slice(&c.to_le_bytes());
            }
            if need_offset64 {
                out.extend_from_slice(&virtual_off.to_le_bytes());
            }
        }
        out.extend_from_slice(comment_slice);

        pos = next_pos;
        parsed_count += 1;
    }

    Ok((out, any_zip64))
}

/// Inspects a `.zip` file and, if it is the final disk of a multi-disk split ZIP (`.z01`, `.z02`, ..., `.zip`),
/// validates all required volumes and builds a zero-copy virtual stream with a patched single-disk
/// Central Directory + EOCD overlay.
///
/// Returns `Ok(None)` for ordinary single-file ZIP archives.
pub fn prepare_split_zip(entry_zip_path: &Path) -> Result<Option<PreparedSplitZip>, ArchiveError> {
    let norm_zip = normalize_extended_path(entry_zip_path);
    let mut last_file = match open_resilient_read(&norm_zip) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(ArchiveError::SourceNotFound(strip_extended_prefix(&norm_zip)));
        }
        Err(e) => return Err(ArchiveError::Io(e)),
    };
    let last_len = last_file.metadata()?.len();
    let Ok(eocd) = parse_zip_eocd_from_last_disk(&mut last_file, last_len) else {
        // Defer non-ZIP/corrupt errors to `zip::ZipArchive::new`.
        return Ok(None);
    };
    drop(last_file);

    let is_multi_disk = eocd.disk_number > 0
        || eocd.cd_disk > 0
        || eocd.locator64_num_disks.unwrap_or(1) > 1;
    if !is_multi_disk {
        return Ok(None);
    }

    if eocd.cd_disk > eocd.disk_number {
        return Err(ArchiveError::Other(format!(
            "Invalid split ZIP: central directory disk {} exceeds last disk {}",
            eocd.cd_disk, eocd.disk_number
        )));
    }
    if eocd.cd_size > MAX_PATCHED_CD_BYTES {
        return Err(ArchiveError::Other(
            "Split ZIP Central Directory exceeds maximum supported size".into(),
        ));
    }

    let parent = norm_zip.parent().unwrap_or_else(|| Path::new("."));
    let zip_name = norm_zip
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| ArchiveError::SourceNotFound(strip_extended_prefix(&norm_zip)))?;
    let base_stem = if zip_name.len() > 4 && zip_name[zip_name.len() - 4..].eq_ignore_ascii_case(".zip")
    {
        &zip_name[..zip_name.len() - 4]
    } else {
        zip_name
            .rsplit_once('.')
            .map(|(s, _)| s)
            .unwrap_or(zip_name)
    };

    let dir_map = read_dir_ci_map(parent);
    let mut volumes = Vec::with_capacity((eocd.disk_number as usize).saturating_add(1));
    let mut missing = Vec::new();
    for disk_idx in 0..eocd.disk_number {
        let part_name = format!("{base_stem}.z{:02}", u64::from(disk_idx) + 1);
        match find_sibling_ci(parent, &part_name, Some(&dir_map)) {
            Some(p) => volumes.push(p),
            None => {
                missing.push(part_name);
                if missing.len() >= 10 {
                    break;
                }
            }
        }
    }
    if !missing.is_empty() {
        return Err(ArchiveError::Other(format!(
            "Missing split ZIP volume(s): {}",
            missing.join(", ")
        )));
    }
    volumes.push(norm_zip);

    let mut segments = Vec::with_capacity(volumes.len());
    let mut total_volume_bytes = 0u64;
    for vol in &volumes {
        let len = std::fs::metadata(vol)?.len();
        segments.push(VolumeSegment {
            path: vol.clone(),
            start: total_volume_bytes,
            len,
        });
        total_volume_bytes = total_volume_bytes.checked_add(len).ok_or_else(|| {
            ArchiveError::Other("Combined split ZIP size overflows u64".into())
        })?;
    }

    let cd_virtual_start = segments[eocd.cd_disk as usize]
        .start
        .checked_add(eocd.cd_offset)
        .ok_or_else(|| ArchiveError::Other("Split ZIP central directory offset overflows u64".into()))?;
    if cd_virtual_start.checked_add(eocd.cd_size).is_none_or(|end| end > total_volume_bytes) {
        return Err(ArchiveError::Other(
            "Split ZIP central directory extends past end of archive volumes".into(),
        ));
    }

    let mut raw_reader = MultiVolumeReader::from_segments(segments.clone(), total_volume_bytes, None);
    raw_reader.seek(SeekFrom::Start(cd_virtual_start))?;
    let mut cd_buf = vec![0u8; eocd.cd_size as usize];
    raw_reader.read_exact(&mut cd_buf)?;

    let (mut overlay, any_zip64) = patch_split_zip_cd(&cd_buf, eocd.num_entries, &segments)?;
    let overlay_start = total_volume_bytes;
    let patched_cd_size = overlay.len() as u64;

    let needs_zip64_eocd = any_zip64
        || eocd.num_entries >= u64::from(U16_MAX_SENTINEL)
        || patched_cd_size >= u64::from(U32_MAX_SENTINEL)
        || overlay_start >= u64::from(U32_MAX_SENTINEL);

    if needs_zip64_eocd {
        let eocd64_virtual_off = overlay_start + patched_cd_size;
        let mut eocd64 = [0u8; 56];
        eocd64[0..4].copy_from_slice(&ZIP64_EOCD_SIG.to_le_bytes());
        eocd64[4..12].copy_from_slice(&44u64.to_le_bytes());
        eocd64[12..14].copy_from_slice(&45u16.to_le_bytes());
        eocd64[14..16].copy_from_slice(&45u16.to_le_bytes());
        // 16..20 disk_number = 0, 20..24 cd_disk = 0
        eocd64[24..32].copy_from_slice(&eocd.num_entries.to_le_bytes());
        eocd64[32..40].copy_from_slice(&eocd.num_entries.to_le_bytes());
        eocd64[40..48].copy_from_slice(&patched_cd_size.to_le_bytes());
        eocd64[48..56].copy_from_slice(&overlay_start.to_le_bytes());
        overlay.extend_from_slice(&eocd64);

        let mut loc = [0u8; 20];
        loc[0..4].copy_from_slice(&ZIP64_EOCD_LOCATOR_SIG.to_le_bytes());
        // 4..8 disk_with_zip64_eocd = 0
        loc[8..16].copy_from_slice(&eocd64_virtual_off.to_le_bytes());
        loc[16..20].copy_from_slice(&1u32.to_le_bytes());
        overlay.extend_from_slice(&loc);
    }

    let entries16 = eocd.num_entries.min(u64::from(U16_MAX_SENTINEL)) as u16;
    let cd_size32 = patched_cd_size.min(u64::from(U32_MAX_SENTINEL)) as u32;
    let cd_offset32 = overlay_start.min(u64::from(U32_MAX_SENTINEL)) as u32;
    let comment_len = eocd.comment.len().min(u16::MAX as usize);

    let mut eocd32 = [0u8; 22];
    eocd32[0..4].copy_from_slice(&ZIP32_EOCD_SIG.to_le_bytes());
    // 4..6 disk = 0, 6..8 cd_disk = 0
    eocd32[8..10].copy_from_slice(&entries16.to_le_bytes());
    eocd32[10..12].copy_from_slice(&entries16.to_le_bytes());
    eocd32[12..16].copy_from_slice(&cd_size32.to_le_bytes());
    eocd32[16..20].copy_from_slice(&cd_offset32.to_le_bytes());
    eocd32[20..22].copy_from_slice(&(comment_len as u16).to_le_bytes());
    overlay.extend_from_slice(&eocd32);
    overlay.extend_from_slice(&eocd.comment[..comment_len]);

    Ok(Some(PreparedSplitZip {
        volumes,
        reader_template: Arc::new(MultiVolumeData {
            segments,
            total_volume_bytes,
            overlay: Some(Arc::from(overlay)),
        }),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::{UnzipOptions, extract_archive, inspect_zip};
    use crate::multi_extract::{ArchiveFormat, detect_archive_format, inspect_archive, is_supported_archive_path};
    use std::io::Write;
    use tempfile::tempdir;
    use zip::write::SimpleFileOptions;
    use zip::{AesMode, CompressionMethod, ZipWriter};

    /// Builds a valid multi-disk split ZIP (`.z01`, ..., `.zip`) from a single-file ZIP
    /// by prepending the 4-byte `PK\x07\x08` spanning signature on disk 0, splitting at
    /// arbitrary boundaries (including mid-entry), and rewriting CDFH + EOCD disk fields.
    fn write_split_zip_from_entries(
        dir: &Path,
        stem: &str,
        split_at: &[usize],
        build_entries: impl FnOnce(&mut ZipWriter<&mut std::io::Cursor<Vec<u8>>>),
    ) -> Vec<PathBuf> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut cursor);
            build_entries(&mut zw);
            zw.finish().unwrap();
        }
        let raw_single = cursor.into_inner();
        let eocd_pos = raw_single
            .windows(4)
            .rposition(|w| w == ZIP32_EOCD_SIG.to_le_bytes())
            .expect("EOCD present");
        let num_entries = read_u16_le(&raw_single, eocd_pos + 10) as usize;
        let cd_size = read_u32_le(&raw_single, eocd_pos + 12) as usize;
        let cd_off = read_u32_le(&raw_single, eocd_pos + 16) as usize;
        let data_region = &raw_single[..cd_off];

        // Prepend the PKZIP spanning signature to disk 0 just like 7-Zip / WinZip.
        let mut stream = Vec::with_capacity(4 + data_region.len());
        stream.extend_from_slice(b"PK\x07\x08");
        stream.extend_from_slice(data_region);

        let mut cuts: Vec<usize> = split_at.to_vec();
        cuts.sort_unstable();
        assert!(!cuts.is_empty());
        assert!(*cuts.last().unwrap() < stream.len());

        let mut disk_slices: Vec<Vec<u8>> = Vec::new();
        let mut disk_starts: Vec<usize> = Vec::new();
        let mut prev = 0usize;
        for cut in cuts {
            disk_starts.push(prev);
            disk_slices.push(stream[prev..cut].to_vec());
            prev = cut;
        }
        disk_starts.push(prev);
        disk_slices.push(stream[prev..].to_vec());

        let last_disk_idx = disk_slices.len() - 1;
        let cd_off_in_last = disk_slices[last_disk_idx].len() as u32;

        // Patch each CDFH entry with (disk_number_start, relative_offset_in_disk).
        let mut cd = raw_single[cd_off..cd_off + cd_size].to_vec();
        let mut cpos = 0usize;
        for _ in 0..num_entries {
            assert_eq!(read_u32_le(&cd, cpos), CDFH_SIG);
            let name_len = read_u16_le(&cd, cpos + 28) as usize;
            let extra_len = read_u16_le(&cd, cpos + 30) as usize;
            let comment_len = read_u16_le(&cd, cpos + 32) as usize;
            let shifted_off = read_u32_le(&cd, cpos + 42) as usize + 4; // +4 for PK\x07\x08
            let disk_idx = disk_starts
                .iter()
                .rposition(|&s| s <= shifted_off)
                .unwrap();
            let rel_off = (shifted_off - disk_starts[disk_idx]) as u32;
            cd[cpos + 34..cpos + 36].copy_from_slice(&(disk_idx as u16).to_le_bytes());
            cd[cpos + 42..cpos + 46].copy_from_slice(&rel_off.to_le_bytes());
            cpos += 46 + name_len + extra_len + comment_len;
        }

        let mut eocd = raw_single[eocd_pos..].to_vec();
        eocd[4..6].copy_from_slice(&(last_disk_idx as u16).to_le_bytes());
        eocd[6..8].copy_from_slice(&(last_disk_idx as u16).to_le_bytes());
        eocd[16..20].copy_from_slice(&cd_off_in_last.to_le_bytes());

        disk_slices[last_disk_idx].extend_from_slice(&cd);
        disk_slices[last_disk_idx].extend_from_slice(&eocd);

        let mut out_paths = Vec::with_capacity(disk_slices.len());
        for (i, bytes) in disk_slices.iter().enumerate() {
            let p = if i < last_disk_idx {
                dir.join(format!("{stem}.z{:02}", i + 1))
            } else {
                dir.join(format!("{stem}.zip"))
            };
            std::fs::write(&p, bytes).unwrap();
            out_paths.push(p);
        }
        out_paths
    }

    #[test]
    fn test_parse_chunk_names_and_stems() {
        let z = parse_chunk_name("GTNH-2.9.0.z01").unwrap();
        assert_eq!(z.kind, VolumeKind::SplitZip);
        assert_eq!(z.base_stem, "GTNH-2.9.0");
        assert_eq!(z.number, 1);
        assert_eq!(clean_stem_for_name("GTNH-2.9.0.z01", Some(ArchiveFormat::Zip)), "GTNH-2.9.0");

        let z100 = parse_chunk_name("pack.Z100").unwrap();
        assert_eq!(z100.kind, VolumeKind::SplitZip);
        assert_eq!(z100.number, 100);

        let bs = parse_chunk_name("proj.tar.gz.002").unwrap();
        assert_eq!(bs.kind, VolumeKind::ByteSplit);
        assert_eq!(bs.number, 2);
        assert_eq!(bs.width, 3);
        assert_eq!(clean_stem_for_name("proj.tar.gz.002", Some(ArchiveFormat::TarGz)), "proj");
        assert_eq!(clean_stem_for_name("data.zip.001", Some(ArchiveFormat::Zip)), "data");

        let rp = parse_chunk_name("game.part02.rar").unwrap();
        assert_eq!(rp.kind, VolumeKind::RarPart);
        assert_eq!(rp.base_stem, "game");
        assert_eq!(rp.number, 2);
        assert_eq!(rp.width, 2);
        assert_eq!(clean_stem_for_name("game.part02.rar", Some(ArchiveFormat::Rar)), "game");

        let ro = parse_chunk_name("legacy.r00").unwrap();
        assert_eq!(ro.kind, VolumeKind::RarOld);
        assert_eq!(ro.base_stem, "legacy");
        assert_eq!(ro.number, 0);
        assert_eq!(clean_stem_for_name("legacy.r00", Some(ArchiveFormat::Rar)), "legacy");

        assert!(parse_chunk_name("normal.zip").is_none());
        assert!(parse_chunk_name("file.01").is_none());
        assert!(parse_chunk_name("file.z1").is_none());
        assert!(parse_chunk_name("notes.txt").is_none());
    }

    #[test]
    fn test_deduplicate_archive_paths() {
        let dir = tempdir().unwrap();
        let z01 = dir.path().join("GTNH-2.9.0.z01");
        let z02 = dir.path().join("GTNH-2.9.0.z02");
        let zip = dir.path().join("GTNH-2.9.0.zip");
        std::fs::write(&z01, b"a").unwrap();
        std::fs::write(&z02, b"b").unwrap();
        std::fs::write(&zip, b"c").unwrap();

        let dedup = deduplicate_archive_paths(&[z01.clone(), z02.clone(), zip.clone()]);
        assert_eq!(dedup, vec![zip.clone()]);

        // When base `.zip` is missing, collapse `.z01` + `.z02` into one item preserving `.z01`.
        std::fs::remove_file(&zip).unwrap();
        let dedup_missing = deduplicate_archive_paths(&[z01.clone(), z02.clone()]);
        assert_eq!(dedup_missing, vec![z01]);
    }

    #[test]
    fn test_split_zip_cross_boundary_stored_deflate_aes_and_delete() {
        let dir = tempdir().unwrap();
        let stored_payload: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();
        let deflate_payload = b"hello split zip deflate! ".repeat(200);
        let aes_payload = b"top secret split aes payload";

        let vols = write_split_zip_from_entries(dir.path(), "GTNH-2.9.0", &[300, 1800], |zw| {
            let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zw.start_file("a/stored_cross.bin", stored).unwrap();
            zw.write_all(&stored_payload).unwrap();

            let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zw.start_file("b/deflated.txt", deflated).unwrap();
            zw.write_all(&deflate_payload).unwrap();

            let aes = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .with_aes_encryption(AesMode::Aes256, "split-pw");
            zw.start_file("c/secret.txt", aes).unwrap();
            zw.write_all(aes_payload).unwrap();
        });
        assert_eq!(vols.len(), 3);
        let (z01, z02, zlast) = (&vols[0], &vols[1], &vols[2]);

        assert_eq!(detect_archive_format(z01), Some(ArchiveFormat::Zip));
        assert!(is_supported_archive_path(z01));
        assert_eq!(
            archive_total_size(z01),
            std::fs::metadata(z01).unwrap().len()
                + std::fs::metadata(z02).unwrap().len()
                + std::fs::metadata(zlast).unwrap().len()
        );

        let expected_bytes =
            (stored_payload.len() + deflate_payload.len() + aes_payload.len()) as u64;
        assert_eq!(inspect_zip(z01).unwrap(), (expected_bytes, 3));
        assert_eq!(inspect_archive(z01).unwrap(), (expected_bytes, 3));

        // Missing password rejected before writing files.
        let out_no_pw = dir.path().join("out_no_pw");
        let err = extract_archive(
            z01,
            &UnzipOptions {
                keep_top_dir: true,
                destination_dir: Some(out_no_pw),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, ArchiveError::PasswordRequired), "got {err:?}");

        // Extract starting from `.z01` with `keep_top_dir: true` verifies stem `GTNH-2.9.0`.
        let out_from_z01 = dir.path().join("out_z01");
        let res = extract_archive(
            z01,
            &UnzipOptions {
                keep_top_dir: true,
                destination_dir: Some(out_from_z01.clone()),
                password: Some("split-pw".into()),
                max_threads: Some(2),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(res.output_dir, out_from_z01.join("GTNH-2.9.0"));
        assert_eq!(res.files_extracted, 3);
        assert_eq!(std::fs::read(res.output_dir.join("a/stored_cross.bin")).unwrap(), stored_payload);
        assert_eq!(std::fs::read(res.output_dir.join("b/deflated.txt")).unwrap(), deflate_payload);
        assert_eq!(std::fs::read(res.output_dir.join("c/secret.txt")).unwrap(), aes_payload);

        // Extract starting from `.zip` with `delete_original: true` deletes all 3 chunks.
        let out_from_zip = dir.path().join("out_zip");
        let res2 = extract_archive(
            zlast,
            &UnzipOptions {
                keep_top_dir: false,
                destination_dir: Some(out_from_zip.clone()),
                password: Some("split-pw".into()),
                delete_original: true,
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(res2.files_extracted, 3);
        assert!(res2.warnings.is_empty(), "warnings: {:?}", res2.warnings);
        for v in &vols {
            assert!(!v.exists(), "expected volume {} to be deleted", v.display());
        }
    }

    #[test]
    fn test_split_zip_missing_volumes_and_mismatched_base() {
        let dir = tempdir().unwrap();
        let vols = write_split_zip_from_entries(dir.path(), "pack", &[100, 200], |zw| {
            let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zw.start_file("f.bin", stored).unwrap();
            zw.write_all(&vec![42u8; 500]).unwrap();
        });
        let (z01, z02, zlast) = (&vols[0], &vols[1], &vols[2]);

        // Gap: delete `.z02`.
        std::fs::remove_file(z02).unwrap();
        let err = extract_archive(z01, &UnzipOptions::default(), None, None).unwrap_err();
        assert!(err.to_string().contains("pack.z02"), "got: {err}");

        // Missing `.zip` entirely.
        std::fs::remove_file(zlast).unwrap();
        let err2 = extract_archive(z01, &UnzipOptions::default(), None, None).unwrap_err();
        assert!(err2.to_string().contains("pack.zip"), "got: {err2}");

        // Unrelated single-disk `.zip` next to `.z01`.
        {
            let f = File::create(zlast).unwrap();
            let mut zw = ZipWriter::new(f);
            zw.start_file("x.txt", SimpleFileOptions::default()).unwrap();
            zw.write_all(b"hi").unwrap();
            zw.finish().unwrap();
        }
        let err3 = extract_archive(z01, &UnzipOptions::default(), None, None).unwrap_err();
        assert!(err3.to_string().contains("not a multi-volume ZIP"), "got: {err3}");
    }

    #[test]
    fn test_patch_split_zip_cd_promotes_to_zip64_over_4gib() {
        let mut cdfh = vec![0u8; 46 + 5];
        cdfh[0..4].copy_from_slice(&CDFH_SIG.to_le_bytes());
        cdfh[6..8].copy_from_slice(&20u16.to_le_bytes()); // version needed
        cdfh[28..30].copy_from_slice(&5u16.to_le_bytes()); // name len
        cdfh[34..36].copy_from_slice(&1u16.to_le_bytes()); // disk 1
        cdfh[42..46].copy_from_slice(&0x1234u32.to_le_bytes()); // rel offset on disk 1
        cdfh[46..51].copy_from_slice(b"a.bin");

        let five_gib = 5u64 * 1024 * 1024 * 1024;
        let segments = vec![
            VolumeSegment { path: PathBuf::from("d.z01"), start: 0, len: five_gib },
            VolumeSegment { path: PathBuf::from("d.zip"), start: five_gib, len: 100_000 },
        ];
        let (patched, any_z64) = patch_split_zip_cd(&cdfh, 1, &segments).unwrap();
        assert!(any_z64);
        assert_eq!(read_u16_le(&patched, 6), 45);
        assert_eq!(read_u16_le(&patched, 30), 12); // 4-byte header + 8-byte offset
        assert_eq!(read_u16_le(&patched, 34), 0); // disk reset to 0
        assert_eq!(read_u32_le(&patched, 42), U32_MAX_SENTINEL);
        assert_eq!(read_u16_le(&patched, 51), ZIP64_EXTRA_ID);
        assert_eq!(read_u16_le(&patched, 53), 8);
        assert_eq!(read_u64_le(&patched, 55), five_gib + 0x1234);
    }

    #[test]
    fn test_byte_split_zip_7z_tar_gz_and_bare_magic() {
        let dir = tempdir().unwrap();

        // 1. `.zip.001`..`.zip.003` opened via `.002`, deleted completely.
        let mut zip_bytes = Vec::new();
        {
            let mut cur = std::io::Cursor::new(&mut zip_bytes);
            let mut zw = ZipWriter::new(&mut cur);
            zw.start_file("sub/hello.txt", SimpleFileOptions::default()).unwrap();
            zw.write_all(b"byte-split zip payload!").unwrap();
            zw.finish().unwrap();
        }
        let chunk = (zip_bytes.len() / 3).max(1);
        let p1 = dir.path().join("myzip.zip.001");
        let p2 = dir.path().join("myzip.zip.002");
        let p3 = dir.path().join("myzip.zip.003");
        std::fs::write(&p1, &zip_bytes[..chunk]).unwrap();
        std::fs::write(&p2, &zip_bytes[chunk..chunk * 2]).unwrap();
        std::fs::write(&p3, &zip_bytes[chunk * 2..]).unwrap();

        assert_eq!(detect_archive_format(&p2), Some(ArchiveFormat::Zip));
        let out_z = dir.path().join("out_bs_zip");
        let res = extract_archive(
            &p2,
            &UnzipOptions {
                keep_top_dir: true,
                destination_dir: Some(out_z.clone()),
                delete_original: true,
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(res.output_dir, out_z.join("myzip"));
        assert_eq!(std::fs::read(res.output_dir.join("sub/hello.txt")).unwrap(), b"byte-split zip payload!");
        assert!(!p1.exists() && !p2.exists() && !p3.exists());

        // 2. Bare `magic.001` / `magic.002` (no `.zip` extension).
        let b1 = dir.path().join("magic.001");
        let b2 = dir.path().join("magic.002");
        std::fs::write(&b1, &zip_bytes[..chunk]).unwrap();
        std::fs::write(&b2, &zip_bytes[chunk..]).unwrap();
        assert_eq!(detect_archive_format(&b2), Some(ArchiveFormat::Zip));
        assert!(is_supported_archive_path(&b2));
        let out_b = dir.path().join("out_bare");
        let res_b = extract_archive(
            &b2,
            &UnzipOptions {
                keep_top_dir: true,
                destination_dir: Some(out_b.clone()),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(res_b.output_dir, out_b.join("magic"));
        assert_eq!(std::fs::read(res_b.output_dir.join("sub/hello.txt")).unwrap(), b"byte-split zip payload!");

        // 3. `.7z.001` / `.7z.002` opened via `.002`.
        let src_7z = dir.path().join("src_7z");
        std::fs::create_dir(&src_7z).unwrap();
        std::fs::write(src_7z.join("item.txt"), b"split 7z data").unwrap();
        let full_7z = dir.path().join("temp.7z");
        sevenz_rust2::compress_to_path(&src_7z, &full_7z).unwrap();
        let sz_bytes = std::fs::read(&full_7z).unwrap();
        let mid = sz_bytes.len() / 2;
        let s1 = dir.path().join("arch.7z.001");
        let s2 = dir.path().join("arch.7z.002");
        std::fs::write(&s1, &sz_bytes[..mid]).unwrap();
        std::fs::write(&s2, &sz_bytes[mid..]).unwrap();
        let out_7z = dir.path().join("out_bs_7z");
        let res_7z = extract_archive(
            &s2,
            &UnzipOptions {
                keep_top_dir: true,
                destination_dir: Some(out_7z.clone()),
                delete_original: true,
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(res_7z.output_dir, out_7z.join("arch"));
        assert_eq!(std::fs::read(res_7z.output_dir.join("item.txt")).unwrap(), b"split 7z data");
        assert!(!s1.exists() && !s2.exists());

        // 4. `.tar.gz.001` / `.tar.gz.002` opened via `.002`.
        let mut tar_buf = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_buf);
            let payload = b"split tar.gz payload";
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, "dir/f.txt", &payload[..]).unwrap();
            builder.finish().unwrap();
        }
        let mut gz_buf = Vec::new();
        {
            let mut enc = flate2::write::GzEncoder::new(&mut gz_buf, flate2::Compression::fast());
            enc.write_all(&tar_buf).unwrap();
            enc.finish().unwrap();
        }
        let gmid = gz_buf.len() / 2;
        let g1 = dir.path().join("bundle.tar.gz.001");
        let g2 = dir.path().join("bundle.tar.gz.002");
        std::fs::write(&g1, &gz_buf[..gmid]).unwrap();
        std::fs::write(&g2, &gz_buf[gmid..]).unwrap();
        let out_tg = dir.path().join("out_bs_tg");
        let res_tg = extract_archive(
            &g2,
            &UnzipOptions {
                keep_top_dir: true,
                destination_dir: Some(out_tg.clone()),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(res_tg.output_dir, out_tg.join("bundle"));
        assert_eq!(std::fs::read(res_tg.output_dir.join("dir/f.txt")).unwrap(), b"split tar.gz payload");

        // 5. Missing middle volume `.002` fails upfront.
        let m1 = dir.path().join("gap.zip.001");
        let m3 = dir.path().join("gap.zip.003");
        std::fs::write(&m1, b"1").unwrap();
        std::fs::write(&m3, b"3").unwrap();
        let err = extract_archive(&m1, &UnzipOptions::default(), None, None).unwrap_err();
        assert!(err.to_string().contains("gap.zip.002"), "got: {err}");

        // 6. Non-archive bare `.001` is not claimed as supported archive.
        let plain = dir.path().join("notes.001");
        std::fs::write(&plain, b"just plain text").unwrap();
        assert!(!is_supported_archive_path(&plain));
    }

    #[test]
    fn test_rar_multipart_discovery_and_gaps() {
        let dir = tempdir().unwrap();

        // Modern `.partXX.rar`
        let p1 = dir.path().join("movie.part01.rar");
        let p2 = dir.path().join("movie.part02.rar");
        let p3 = dir.path().join("movie.part03.rar");
        std::fs::write(&p1, b"Rar!\x1A\x07\x01\x00").unwrap();
        std::fs::write(&p2, b"part2").unwrap();
        std::fs::write(&p3, b"part3").unwrap();

        let res = resolve_archive(&p2).unwrap();
        assert_eq!(strip_extended_prefix(&res.entry_path), p1);
        assert_eq!(
            res.volumes.iter().map(|v| strip_extended_prefix(v)).collect::<Vec<_>>(),
            vec![p1.clone(), p2.clone(), p3.clone()]
        );
        assert!(res.is_multipart);
        assert_eq!(res.display_stem, "movie");
        assert_eq!(deduplicate_archive_paths(&[p2.clone(), p3.clone()]), vec![p1.clone()]);

        // Verify byte-split temp concatenation cleans up on drop and unregisters from journal.
        let guard = materialize_byte_split_to_temp(&[p1.clone(), p2.clone()], None, None).unwrap();
        let temp_path = guard.path.clone();
        let mut expected_concat = std::fs::read(&p1).unwrap();
        expected_concat.extend_from_slice(&std::fs::read(&p2).unwrap());
        assert_eq!(std::fs::read(&temp_path).unwrap(), expected_concat);
        drop(guard);
        assert!(!temp_path.exists());

        std::fs::remove_file(&p2).unwrap();
        let err = resolve_archive(&p3).unwrap_err();
        assert!(err.to_string().contains("movie.part02.rar"), "got: {err}");

        // Legacy `.rar` + `.r00` + `.r01`
        let lr = dir.path().join("old.rar");
        let r00 = dir.path().join("old.r00");
        let r01 = dir.path().join("old.r01");
        std::fs::write(&lr, b"Rar!\x1A\x07\x00").unwrap();
        std::fs::write(&r00, b"r00").unwrap();
        std::fs::write(&r01, b"r01").unwrap();

        assert_eq!(detect_archive_format(&r01), Some(ArchiveFormat::Rar));
        let res_r = resolve_archive(&r01).unwrap();
        assert_eq!(strip_extended_prefix(&res_r.entry_path), lr);
        assert_eq!(
            res_r.volumes.iter().map(|v| strip_extended_prefix(v)).collect::<Vec<_>>(),
            vec![lr.clone(), r00.clone(), r01.clone()]
        );
        assert_eq!(res_r.display_stem, "old");

        let res_base = resolve_archive(&lr).unwrap();
        assert_eq!(
            res_base.volumes.iter().map(|v| strip_extended_prefix(v)).collect::<Vec<_>>(),
            vec![lr.clone(), r00.clone(), r01.clone()]
        );

        // Orphan `.r01` without `.rar` or `.r00` is not falsely treated as an archive.
        let orphan = dir.path().join("unrelated.r01");
        std::fs::write(&orphan, b"random data").unwrap();
        assert!(!is_supported_archive_path(&orphan));
    }
}
