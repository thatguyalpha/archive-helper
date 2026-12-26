use crate::error::ArchiveError;
use crate::extract::{
    ExtractResult, UnzipOptions, create_collision_safe_file, ensure_safe_dir_tree,
    is_reparse_or_symlink, is_safe_entry_path,
};
use crate::fs::{normalize_extended_path, normalize_output_path, open_resilient_read, strip_extended_prefix};
use crate::multipart::{MultiVolumeReader, ResolvedArchive, VolumeKind, ZipSourceReader};
use crate::progress::{CancellationToken, OperationStage, ProgressUpdate, SharedProgress};
use std::collections::HashSet;
use std::fs::FileTimes;
use std::io::{BufReader, Cursor, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const STREAM_BUF_SIZE: usize = 1024 * 1024;
const TAR_MAGIC_OFFSET: usize = 257;
const TAR_MAGIC: &[u8; 5] = b"ustar";

/// Supported archive formats for extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    Rar,
    SevenZ,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
    Gz,
    Bz2,
    Xz,
    Zst,
}

impl ArchiveFormat {
    pub fn is_zip(self) -> bool {
        self == ArchiveFormat::Zip
    }

    pub fn display_name(self) -> &'static str {
        match self {
            ArchiveFormat::Zip => "ZIP",
            ArchiveFormat::Rar => "RAR",
            ArchiveFormat::SevenZ => "7Z",
            ArchiveFormat::Tar => "TAR",
            ArchiveFormat::TarGz => "TAR.GZ",
            ArchiveFormat::TarBz2 => "TAR.BZ2",
            ArchiveFormat::TarXz => "TAR.XZ",
            ArchiveFormat::TarZst => "TAR.ZST",
            ArchiveFormat::Gz => "GZ",
            ArchiveFormat::Bz2 => "BZ2",
            ArchiveFormat::Xz => "XZ",
            ArchiveFormat::Zst => "ZST",
        }
    }
}

/// Detects the archive format from the filename extension, falling back to magic bytes if present on disk.
pub fn detect_archive_format(path: &Path) -> Option<ArchiveFormat> {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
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
        if let Some((_, ext)) = lower.rsplit_once('.') {
            match ext {
                "zip" | "osz" | "osk" | "qp" | "qs" => return Some(ArchiveFormat::Zip),
                "rar" => return Some(ArchiveFormat::Rar),
                "7z" => return Some(ArchiveFormat::SevenZ),
                "tar" => return Some(ArchiveFormat::Tar),
                "gz" => return Some(ArchiveFormat::Gz),
                "bz2" => return Some(ArchiveFormat::Bz2),
                "xz" => return Some(ArchiveFormat::Xz),
                "zst" => return Some(ArchiveFormat::Zst),
                _ => {}
            }
        }
    }

    if let Some(fmt) = crate::multipart::detect_chunk_archive_format(path) {
        return Some(fmt);
    }

    detect_format_by_magic(path)
}

pub(crate) fn detect_format_by_magic(path: &Path) -> Option<ArchiveFormat> {
    let mut file = open_resilient_read(path).ok()?;
    let mut header = [0u8; 512];
    let mut filled = 0usize;
    while filled < header.len() {
        match file.read(&mut header[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    let b = &header[..filled];
    if b.len() >= 4
        && (b.starts_with(b"PK\x03\x04")
            || b.starts_with(b"PK\x05\x06")
            || b.starts_with(b"PK\x07\x08"))
    {
        return Some(ArchiveFormat::Zip);
    }
    if b.len() >= 6 && b.starts_with(b"Rar!\x1A\x07") {
        return Some(ArchiveFormat::Rar);
    }
    if b.len() >= 6 && b.starts_with(b"7z\xBC\xAF\x27\x1C") {
        return Some(ArchiveFormat::SevenZ);
    }
    if b.len() >= 2 && b[0] == 0x1F && b[1] == 0x8B {
        return Some(ArchiveFormat::Gz);
    }
    if b.len() >= 3 && b.starts_with(b"BZh") {
        return Some(ArchiveFormat::Bz2);
    }
    if b.len() >= 6 && b.starts_with(b"\xFD7zXZ\x00") {
        return Some(ArchiveFormat::Xz);
    }
    if b.len() >= 4 && b.starts_with(b"\x28\xB5\x2F\xFD") {
        return Some(ArchiveFormat::Zst);
    }
    if b.len() >= TAR_MAGIC_OFFSET + TAR_MAGIC.len()
        && &b[TAR_MAGIC_OFFSET..TAR_MAGIC_OFFSET + TAR_MAGIC.len()] == TAR_MAGIC
    {
        return Some(ArchiveFormat::Tar);
    }
    None
}

/// Returns true if `path` matches a supported archive format by extension or magic header.
pub fn is_supported_archive_path(path: &Path) -> bool {
    detect_archive_format(path).is_some()
}

/// Computes the sanitized archive stem, stripping chunk and compound extensions like `.tar.gz`, `.z01`, `.zip.001`, and `.part01.rar`.
pub fn archive_display_stem(path: &Path, fmt: ArchiveFormat) -> String {
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Extracted".to_string());
    crate::multipart::clean_stem_for_name(&file_name, Some(fmt))
}

/// Inspects an archive of any supported format (including split/multi-volume sets) and returns
/// `(estimated_bytes, file_count)`. For encrypted archives, byte-split RAR, or compressed
/// single-stream formats, falls back to summed volume size and 1.
pub fn inspect_archive(path: &Path) -> Result<(u64, usize), ArchiveError> {
    let fallback_len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let Ok(resolved) = crate::multipart::resolve_archive(path) else {
        return Ok((fallback_len, 1));
    };
    let fmt = resolved
        .inner_format
        .or_else(|| detect_archive_format(&resolved.entry_path))
        .unwrap_or(ArchiveFormat::Zip);
    let total_vol_bytes = if resolved.volumes.is_empty() {
        fallback_len
    } else {
        crate::multipart::sum_volume_sizes(&resolved.volumes)
    };

    if resolved.kind == Some(VolumeKind::ByteSplit) {
        return match fmt {
            ArchiveFormat::Zip => match MultiVolumeReader::from_paths(&resolved.volumes) {
                Ok(reader) => Ok(crate::extract::inspect_zip_reader(reader).unwrap_or((total_vol_bytes, 1))),
                Err(_) => Ok((total_vol_bytes, 1)),
            },
            ArchiveFormat::SevenZ => match MultiVolumeReader::from_paths(&resolved.volumes) {
                Ok(reader) => match sevenz_rust2::ArchiveReader::new(reader, sevenz_rust2::Password::empty()) {
                    Ok(r) => {
                        let mut bytes = 0u64;
                        let mut files = 0usize;
                        for e in &r.archive().files {
                            if !e.is_directory && !e.is_anti_item {
                                bytes = bytes.saturating_add(e.size);
                                files += 1;
                            }
                        }
                        Ok((bytes, files.max(1)))
                    }
                    Err(_) => Ok((total_vol_bytes, 1)),
                },
                Err(_) => Ok((total_vol_bytes, 1)),
            },
            ArchiveFormat::Tar => match MultiVolumeReader::from_paths(&resolved.volumes) {
                Ok(reader) => {
                    let mut archive = tar::Archive::new(BufReader::with_capacity(256 * 1024, reader));
                    let mut bytes = 0u64;
                    let mut files = 0usize;
                    if let Ok(entries) = archive.entries() {
                        for entry in entries.flatten() {
                            if entry.header().entry_type().is_file() {
                                bytes = bytes.saturating_add(entry.size());
                                files += 1;
                            }
                        }
                    }
                    Ok((bytes.max(total_vol_bytes), files.max(1)))
                }
                Err(_) => Ok((total_vol_bytes, 1)),
            },
            _ => Ok((total_vol_bytes, 1)),
        };
    }

    match fmt {
        ArchiveFormat::Zip => match crate::multipart::prepare_split_zip(&resolved.entry_path) {
            Ok(Some(prepared)) => {
                let split_bytes = crate::multipart::sum_volume_sizes(&prepared.volumes);
                Ok(crate::extract::inspect_zip_reader(prepared.to_reader())
                    .unwrap_or((split_bytes.max(fallback_len), 1)))
            }
            Ok(None) if resolved.kind == Some(VolumeKind::SplitZip) => Ok((fallback_len, 1)),
            Ok(None) => match open_resilient_read(&resolved.entry_path) {
                Ok(f) => Ok(crate::extract::inspect_zip_reader(f).unwrap_or((total_vol_bytes, 1))),
                Err(_) => Ok((total_vol_bytes, 1)),
            },
            Err(_) => Ok((total_vol_bytes, 1)),
        },
        ArchiveFormat::SevenZ => {
            let norm = normalize_extended_path(&resolved.entry_path);
            let reader =
                sevenz_rust2::ArchiveReader::open(&norm, sevenz_rust2::Password::empty());
            match reader {
                Ok(r) => {
                    let mut bytes = 0u64;
                    let mut files = 0usize;
                    for e in &r.archive().files {
                        if !e.is_directory && !e.is_anti_item {
                            bytes = bytes.saturating_add(e.size);
                            files += 1;
                        }
                    }
                    Ok((bytes, files.max(1)))
                }
                Err(_) => Ok((total_vol_bytes, 1)),
            }
        }
        ArchiveFormat::Rar => {
            let open_path = rar_compatible_path(&resolved.entry_path);
            let archive = unrar::Archive::new(&open_path).open_for_listing();
            match archive {
                Ok(mut list) => {
                    let mut bytes = 0u64;
                    let mut files = 0usize;
                    while let Ok(Some(header)) = list.read_header() {
                        let entry = header.entry();
                        if !entry.is_directory() {
                            bytes = bytes.saturating_add(entry.unpacked_size);
                            files += 1;
                        }
                        match header.skip() {
                            Ok(next) => list = next,
                            Err(_) => break,
                        }
                    }
                    Ok((bytes, files.max(1)))
                }
                Err(_) => Ok((total_vol_bytes, 1)),
            }
        }
        ArchiveFormat::Tar => {
            let file = open_resilient_read(&resolved.entry_path)?;
            let mut archive = tar::Archive::new(BufReader::with_capacity(256 * 1024, file));
            let mut bytes = 0u64;
            let mut files = 0usize;
            if let Ok(entries) = archive.entries() {
                for entry in entries.flatten() {
                    if entry.header().entry_type().is_file() {
                        bytes = bytes.saturating_add(entry.size());
                        files += 1;
                    }
                }
            }
            Ok((bytes.max(total_vol_bytes), files.max(1)))
        }
        ArchiveFormat::TarGz
        | ArchiveFormat::TarBz2
        | ArchiveFormat::TarXz
        | ArchiveFormat::TarZst
        | ArchiveFormat::Gz
        | ArchiveFormat::Bz2
        | ArchiveFormat::Xz
        | ArchiveFormat::Zst => Ok((total_vol_bytes, 1)),
    }
}

fn rar_compatible_path(path: &Path) -> PathBuf {
    let stripped = strip_extended_prefix(path);
    let len = stripped.as_os_str().as_encoded_bytes().len();
    if len < 255 {
        stripped
    } else {
        normalize_extended_path(path)
    }
}

fn prepare_target_dirs(
    archive_path: &Path,
    stem: &str,
    options: &UnzipOptions,
) -> Result<(PathBuf, PathBuf), ArchiveError> {
    let raw_base_dir = match &options.destination_dir {
        Some(dir) => dir.clone(),
        None => archive_path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".")),
    };
    let base_dir = normalize_output_path(&raw_base_dir);
    let target_dir = if options.keep_top_dir {
        base_dir.join(stem)
    } else {
        base_dir.clone()
    };

    std::fs::create_dir_all(&base_dir)?;
    if options.keep_top_dir {
        match std::fs::create_dir(&target_dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if is_reparse_or_symlink(&target_dir)? {
                    return Err(ArchiveError::ZipSlipDetected(stem.to_string()));
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok((base_dir, target_dir))
}

fn normalize_safe_relative_path(raw: &str, is_dir: bool) -> Result<Option<PathBuf>, ArchiveError> {
    let mut out = PathBuf::new();
    for seg in raw.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(ArchiveError::ZipSlipDetected(raw.to_string()));
        }
        if seg.contains(':') {
            return Err(ArchiveError::ZipSlipDetected(raw.to_string()));
        }
        out.push(seg);
    }
    if out.as_os_str().is_empty() {
        if is_dir {
            return Ok(None);
        }
        return Err(ArchiveError::ZipSlipDetected(raw.to_string()));
    }
    if !is_safe_entry_path(&out, is_dir) {
        return Err(ArchiveError::ZipSlipDetected(raw.to_string()));
    }
    Ok(Some(out))
}

fn sanitize_path_buf(path: &Path, is_dir: bool) -> Result<Option<PathBuf>, ArchiveError> {
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(s) => {
                parts.push(s.to_string_lossy().into_owned());
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ArchiveError::ZipSlipDetected(
                    path.to_string_lossy().into_owned(),
                ));
            }
        }
    }
    let joined = parts.join("/");
    normalize_safe_relative_path(&joined, is_dir)
}

fn ensure_parent_dir_safe(
    target_dir: &Path,
    rel_file: &Path,
    verified_dirs: &mut HashSet<PathBuf>,
) -> Result<(), ArchiveError> {
    let Some(rel_dir) = rel_file.parent() else {
        return Ok(());
    };
    if rel_dir.as_os_str().is_empty() {
        return Ok(());
    }
    let check_path = target_dir.join(rel_dir);
    if verified_dirs.contains(&check_path) {
        return Ok(());
    }
    ensure_safe_dir_tree(target_dir, &[rel_dir])?;
    let mut cur = target_dir.to_path_buf();
    for comp in rel_dir.components() {
        cur.push(comp);
        verified_dirs.insert(cur.clone());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn finish_extraction(
    volumes: &[PathBuf],
    target_dir: &Path,
    options: &UnzipOptions,
    progress: &SharedProgress,
    bytes_extracted: u64,
    files_extracted: usize,
    total_files: usize,
    start_time: Instant,
) -> ExtractResult {
    let warnings = if options.delete_original {
        progress.send_immediate(OperationStage::CleaningUp, None);
        crate::multipart::delete_volumes(volumes)
    } else {
        Vec::new()
    };
    progress.send_immediate(OperationStage::Completed, None);
    ExtractResult {
        output_dir: strip_extended_prefix(target_dir),
        bytes_extracted,
        files_extracted,
        total_files,
        elapsed: start_time.elapsed(),
        warnings,
    }
}

fn check_cancelled(cancellation: Option<&CancellationToken>) -> Result<(), ArchiveError> {
    if let Some(token) = cancellation {
        token.check_cancelled()?;
    }
    Ok(())
}

fn copy_with_progress<R: Read + ?Sized>(
    reader: &mut R,
    writer: &mut impl Write,
    buf: &mut [u8],
    cancellation: Option<&CancellationToken>,
    progress: &SharedProgress,
    item_name: &str,
) -> Result<u64, ArchiveError> {
    let mut written = 0u64;
    loop {
        check_cancelled(cancellation)?;
        let n = match reader.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(ArchiveError::Io(e)),
        };
        writer.write_all(&buf[..n])?;
        written += n as u64;
        progress.add_bytes_and_report_lazy(n as u64, OperationStage::Extracting, || {
            Some(item_name.to_string())
        });
    }
    Ok(written)
}

fn open_non_zip_reader(resolved: &ResolvedArchive) -> Result<ZipSourceReader, ArchiveError> {
    if resolved.kind == Some(VolumeKind::ByteSplit) {
        let multi = MultiVolumeReader::from_paths(&resolved.volumes)
            .map_err(map_not_found(&resolved.entry_path))?;
        Ok(ZipSourceReader::Multi(multi))
    } else {
        let file = open_resilient_read(&resolved.entry_path)
            .map_err(map_not_found(&resolved.entry_path))?;
        Ok(ZipSourceReader::Single(file))
    }
}

pub(crate) fn extract_non_zip_resolved(
    resolved: &ResolvedArchive,
    fmt: ArchiveFormat,
    options: &UnzipOptions,
    cancellation: Option<&CancellationToken>,
    progress_tx: Option<crossbeam_channel::Sender<ProgressUpdate>>,
    operation_id: Option<&str>,
) -> Result<ExtractResult, ArchiveError> {
    check_cancelled(cancellation)?;
    match fmt {
        ArchiveFormat::Zip => Err(ArchiveError::Other(
            "Internal error: ZIP dispatched to non-ZIP extractor".into(),
        )),
        ArchiveFormat::SevenZ => {
            let raw = open_non_zip_reader(resolved)?;
            extract_7z(resolved, raw, options, cancellation, progress_tx, operation_id)
        }
        ArchiveFormat::Rar => {
            extract_rar(resolved, options, cancellation, progress_tx, operation_id)
        }
        ArchiveFormat::Tar => {
            let raw = open_non_zip_reader(resolved)?;
            let reader = BufReader::with_capacity(STREAM_BUF_SIZE, raw);
            extract_tar_reader(resolved, reader, options, cancellation, progress_tx, operation_id)
        }
        ArchiveFormat::TarGz => {
            let raw = open_non_zip_reader(resolved)?;
            let dec = flate2::read::MultiGzDecoder::new(BufReader::with_capacity(STREAM_BUF_SIZE, raw));
            extract_tar_reader(resolved, dec, options, cancellation, progress_tx, operation_id)
        }
        ArchiveFormat::TarBz2 => {
            let raw = open_non_zip_reader(resolved)?;
            let dec = bzip2::read::MultiBzDecoder::new(BufReader::with_capacity(STREAM_BUF_SIZE, raw));
            extract_tar_reader(resolved, dec, options, cancellation, progress_tx, operation_id)
        }
        ArchiveFormat::TarXz => {
            let raw = open_non_zip_reader(resolved)?;
            let dec = xz2::read::XzDecoder::new_multi_decoder(BufReader::with_capacity(STREAM_BUF_SIZE, raw));
            extract_tar_reader(resolved, dec, options, cancellation, progress_tx, operation_id)
        }
        ArchiveFormat::TarZst => {
            let raw = open_non_zip_reader(resolved)?;
            let dec = zstd::stream::read::Decoder::new(BufReader::with_capacity(STREAM_BUF_SIZE, raw))?;
            extract_tar_reader(resolved, dec, options, cancellation, progress_tx, operation_id)
        }
        ArchiveFormat::Gz => {
            let raw = open_non_zip_reader(resolved)?;
            let dec = flate2::read::MultiGzDecoder::new(BufReader::with_capacity(STREAM_BUF_SIZE, raw));
            extract_maybe_tar_stream(resolved, fmt, dec, options, cancellation, progress_tx, operation_id)
        }
        ArchiveFormat::Bz2 => {
            let raw = open_non_zip_reader(resolved)?;
            let dec = bzip2::read::MultiBzDecoder::new(BufReader::with_capacity(STREAM_BUF_SIZE, raw));
            extract_maybe_tar_stream(resolved, fmt, dec, options, cancellation, progress_tx, operation_id)
        }
        ArchiveFormat::Xz => {
            let raw = open_non_zip_reader(resolved)?;
            let dec = xz2::read::XzDecoder::new_multi_decoder(BufReader::with_capacity(STREAM_BUF_SIZE, raw));
            extract_maybe_tar_stream(resolved, fmt, dec, options, cancellation, progress_tx, operation_id)
        }
        ArchiveFormat::Zst => {
            let raw = open_non_zip_reader(resolved)?;
            let dec = zstd::stream::read::Decoder::new(BufReader::with_capacity(STREAM_BUF_SIZE, raw))?;
            extract_maybe_tar_stream(resolved, fmt, dec, options, cancellation, progress_tx, operation_id)
        }
    }
}

fn map_not_found(path: &Path) -> impl FnOnce(std::io::Error) -> ArchiveError + '_ {
    move |e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ArchiveError::SourceNotFound(path.to_path_buf())
        } else {
            ArchiveError::Io(e)
        }
    }
}

fn extract_maybe_tar_stream<R: Read>(
    resolved: &ResolvedArchive,
    _fmt: ArchiveFormat,
    mut decoder: R,
    options: &UnzipOptions,
    cancellation: Option<&CancellationToken>,
    progress_tx: Option<crossbeam_channel::Sender<ProgressUpdate>>,
    operation_id: Option<&str>,
) -> Result<ExtractResult, ArchiveError> {
    let mut head = [0u8; 512];
    let mut filled = 0usize;
    while filled < head.len() {
        match decoder.read(&mut head[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(ArchiveError::Io(e)),
        }
    }
    let is_tar = filled >= TAR_MAGIC_OFFSET + TAR_MAGIC.len()
        && &head[TAR_MAGIC_OFFSET..TAR_MAGIC_OFFSET + TAR_MAGIC.len()] == TAR_MAGIC;
    let chained = Cursor::new(head[..filled].to_vec()).chain(decoder);
    if is_tar {
        extract_tar_reader(resolved, chained, options, cancellation, progress_tx, operation_id)
    } else {
        extract_single_stream(resolved, chained, options, cancellation, progress_tx, operation_id)
    }
}

fn extract_single_stream<R: Read>(
    resolved: &ResolvedArchive,
    mut reader: R,
    options: &UnzipOptions,
    cancellation: Option<&CancellationToken>,
    progress_tx: Option<crossbeam_channel::Sender<ProgressUpdate>>,
    operation_id: Option<&str>,
) -> Result<ExtractResult, ArchiveError> {
    let start_time = Instant::now();
    let stem = resolved.display_stem.clone();
    let (_base_dir, target_dir) = prepare_target_dirs(&resolved.entry_path, &stem, options)?;
    let out_name = if stem.is_empty() {
        "output".to_string()
    } else {
        stem.clone()
    };
    let out_base = target_dir.join(&out_name);
    let (mut out_file, out_path) = create_collision_safe_file(&out_base)?;

    let est_size = crate::multipart::sum_volume_sizes(&resolved.volumes);
    let op_id = operation_id
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("unzip-{}", fastrand::u64(..)));
    let progress = SharedProgress::new(op_id, stem, est_size, 1, progress_tx);
    progress.send_immediate(OperationStage::Extracting, Some(out_name.clone()));

    let mut buf = vec![0u8; STREAM_BUF_SIZE];
    let write_res = copy_with_progress(&mut reader, &mut out_file, &mut buf, cancellation, &progress, &out_name);
    let bytes_written = match write_res {
        Ok(b) => b,
        Err(e) => {
            drop(out_file);
            let _ = std::fs::remove_file(&out_path);
            return Err(e);
        }
    };
    if options.keep_mtime
        && let Ok(meta) = std::fs::metadata(&resolved.entry_path)
        && let Ok(mtime) = meta.modified()
    {
        let _ = out_file.set_times(FileTimes::new().set_modified(mtime));
    }
    drop(out_file);
    progress.inc_files_and_report_lazy(OperationStage::Extracting, || Some(out_name));

    Ok(finish_extraction(
        &resolved.volumes,
        &target_dir,
        options,
        &progress,
        bytes_written,
        1,
        1,
        start_time,
    ))
}

fn extract_tar_reader<R: Read>(
    resolved: &ResolvedArchive,
    reader: R,
    options: &UnzipOptions,
    cancellation: Option<&CancellationToken>,
    progress_tx: Option<crossbeam_channel::Sender<ProgressUpdate>>,
    operation_id: Option<&str>,
) -> Result<ExtractResult, ArchiveError> {
    let start_time = Instant::now();
    let stem = resolved.display_stem.clone();
    let (_base_dir, target_dir) = prepare_target_dirs(&resolved.entry_path, &stem, options)?;

    let est_size = crate::multipart::sum_volume_sizes(&resolved.volumes);
    let op_id = operation_id
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("unzip-{}", fastrand::u64(..)));
    let progress = SharedProgress::new(op_id, stem, est_size, 0, progress_tx);
    progress.send_immediate(OperationStage::Extracting, None);

    let mut archive = tar::Archive::new(reader);
    let mut verified_dirs = HashSet::new();
    verified_dirs.insert(target_dir.clone());
    let mut buf = vec![0u8; STREAM_BUF_SIZE];
    let mut bytes_extracted = 0u64;
    let mut files_extracted = 0usize;

    let entries = archive.entries()?;
    for entry_res in entries {
        check_cancelled(cancellation)?;
        let mut entry = entry_res?;
        let entry_type = entry.header().entry_type();
        let raw_path = entry.path()?.into_owned();
        let is_dir = entry_type.is_dir();

        if entry_type.is_symlink() || entry_type.is_hard_link() {
            // Skip link entries rather than creating potentially unsafe reparse links on Windows.
            continue;
        }

        let Some(rel_path) = sanitize_path_buf(&raw_path, is_dir)? else {
            continue;
        };

        if is_dir {
            ensure_safe_dir_tree(&target_dir, &[rel_path.as_path()])?;
            let mut cur = target_dir.clone();
            for comp in rel_path.components() {
                cur.push(comp);
                verified_dirs.insert(cur.clone());
            }
            continue;
        }

        if !entry_type.is_file() {
            continue;
        }

        ensure_parent_dir_safe(&target_dir, &rel_path, &mut verified_dirs)?;
        let mtime = if options.keep_mtime {
            entry
                .header()
                .mtime()
                .ok()
                .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        } else {
            None
        };

        let base_out = target_dir.join(&rel_path);
        let (mut out_file, out_path) = create_collision_safe_file(&base_out)?;
        let rel_str = rel_path.to_string_lossy().into_owned();
        let written = match copy_with_progress(&mut entry, &mut out_file, &mut buf, cancellation, &progress, &rel_str) {
            Ok(b) => b,
            Err(e) => {
                drop(out_file);
                let _ = std::fs::remove_file(&out_path);
                return Err(e);
            }
        };
        if let Some(m) = mtime {
            let _ = out_file.set_times(FileTimes::new().set_modified(m));
        }
        drop(out_file);
        bytes_extracted += written;
        files_extracted += 1;
        progress.inc_files_and_report_lazy(OperationStage::Extracting, || Some(rel_str));
    }

    Ok(finish_extraction(
        &resolved.volumes,
        &target_dir,
        options,
        &progress,
        bytes_extracted,
        files_extracted,
        files_extracted,
        start_time,
    ))
}

fn extract_7z<R: Read + Seek>(
    resolved: &ResolvedArchive,
    source_reader: R,
    options: &UnzipOptions,
    cancellation: Option<&CancellationToken>,
    progress_tx: Option<crossbeam_channel::Sender<ProgressUpdate>>,
    operation_id: Option<&str>,
) -> Result<ExtractResult, ArchiveError> {
    let start_time = Instant::now();
    let has_password = options.password.as_ref().is_some_and(|p| !p.is_empty());
    let pw = options
        .password
        .as_deref()
        .map(sevenz_rust2::Password::from)
        .unwrap_or_else(sevenz_rust2::Password::empty);

    let mut reader = sevenz_rust2::ArchiveReader::new(source_reader, pw).map_err(|e| match e {
        sevenz_rust2::Error::PasswordRequired => ArchiveError::PasswordRequired,
        sevenz_rust2::Error::MaybeBadPassword(_) => {
            if has_password {
                ArchiveError::WrongPassword
            } else {
                ArchiveError::PasswordRequired
            }
        }
        other => ArchiveError::Other(format!("7z error: {other}")),
    })?;

    let mut total_bytes = 0u64;
    let mut total_files = 0usize;
    let mut safe_dirs = Vec::new();
    for entry in &reader.archive().files {
        if entry.is_anti_item {
            continue;
        }
        if let Some(rel) = normalize_safe_relative_path(&entry.name, entry.is_directory)? {
            if entry.is_directory {
                safe_dirs.push(rel);
            } else {
                total_bytes = total_bytes.saturating_add(entry.size);
                total_files += 1;
            }
        }
    }

    let stem = resolved.display_stem.clone();
    let (_base_dir, target_dir) = prepare_target_dirs(&resolved.entry_path, &stem, options)?;
    if !safe_dirs.is_empty() {
        let dir_refs: Vec<&Path> = safe_dirs.iter().map(PathBuf::as_path).collect();
        ensure_safe_dir_tree(&target_dir, &dir_refs)?;
    }

    let op_id = operation_id
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("unzip-{}", fastrand::u64(..)));
    let progress = SharedProgress::new(op_id, stem, total_bytes, total_files, progress_tx);
    progress.send_immediate(OperationStage::Extracting, None);

    let mut verified_dirs = HashSet::new();
    verified_dirs.insert(target_dir.clone());
    let mut buf = vec![0u8; STREAM_BUF_SIZE];
    let mut bytes_extracted = 0u64;
    let mut files_extracted = 0usize;
    let mut callback_err: Option<ArchiveError> = None;

    let res = reader.for_each_entries(|entry, data| {
        if let Err(e) = check_cancelled(cancellation) {
            callback_err = Some(e);
            return Ok(false);
        }
        if entry.is_anti_item || entry.is_directory {
            return Ok(true);
        }
        let rel_path = match normalize_safe_relative_path(&entry.name, false) {
            Ok(Some(p)) => p,
            Ok(None) => return Ok(true),
            Err(e) => {
                callback_err = Some(e);
                return Ok(false);
            }
        };
        if let Err(e) = ensure_parent_dir_safe(&target_dir, &rel_path, &mut verified_dirs) {
            callback_err = Some(e);
            return Ok(false);
        }
        let base_out = target_dir.join(&rel_path);
        let (mut out_file, out_path) = match create_collision_safe_file(&base_out) {
            Ok(pair) => pair,
            Err(e) => {
                callback_err = Some(ArchiveError::Io(e));
                return Ok(false);
            }
        };
        let rel_str = rel_path.to_string_lossy().into_owned();
        let written = match copy_with_progress(data, &mut out_file, &mut buf, cancellation, &progress, &rel_str) {
            Ok(b) => b,
            Err(e) => {
                drop(out_file);
                let _ = std::fs::remove_file(&out_path);
                callback_err = Some(e);
                return Ok(false);
            }
        };
        if options.keep_mtime && entry.has_last_modified_date {
            if entry.last_modified_date >= sevenz_rust2::NtTime::new(0)
                && entry.last_modified_date < sevenz_rust2::NtTime::new(i64::MAX as u64)
            {
                let m: SystemTime = entry.last_modified_date.into();
                let _ = out_file.set_times(FileTimes::new().set_modified(m));
            }
        }
        drop(out_file);
        bytes_extracted += written;
        files_extracted += 1;
        progress.inc_files_and_report_lazy(OperationStage::Extracting, || Some(rel_str));
        Ok(true)
    });

    if let Some(e) = callback_err {
        return Err(e);
    }
    if let Err(e) = res {
        return Err(match e {
            sevenz_rust2::Error::PasswordRequired => ArchiveError::PasswordRequired,
            sevenz_rust2::Error::MaybeBadPassword(_) => {
                if has_password {
                    ArchiveError::WrongPassword
                } else {
                    ArchiveError::PasswordRequired
                }
            }
            other => ArchiveError::Other(format!("7z error: {other}")),
        });
    }
    drop(reader);

    Ok(finish_extraction(
        &resolved.volumes,
        &target_dir,
        options,
        &progress,
        bytes_extracted,
        files_extracted,
        total_files,
        start_time,
    ))
}

fn collision_safe_path_only(base_path: &Path) -> PathBuf {
    if !base_path.exists() {
        return base_path.to_path_buf();
    }
    let parent = base_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = base_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = base_path.extension().and_then(|e| e.to_str());
    for counter in 1..=100_000 {
        let name = match ext {
            Some(e) => format!("{stem} ({counter}).{e}"),
            None => format!("{stem} ({counter})"),
        };
        let candidate = parent.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    base_path.to_path_buf()
}

fn map_unrar_error(err: unrar::error::UnrarError, has_password: bool) -> ArchiveError {
    match err.code {
        unrar::error::Code::MissingPassword => ArchiveError::PasswordRequired,
        unrar::error::Code::BadPassword => {
            if has_password {
                ArchiveError::WrongPassword
            } else {
                ArchiveError::PasswordRequired
            }
        }
        _ => ArchiveError::Other(format!("RAR error: {err}")),
    }
}

fn extract_rar(
    resolved: &ResolvedArchive,
    options: &UnzipOptions,
    cancellation: Option<&CancellationToken>,
    progress_tx: Option<crossbeam_channel::Sender<ProgressUpdate>>,
    operation_id: Option<&str>,
) -> Result<ExtractResult, ArchiveError> {
    let start_time = Instant::now();
    let temp_guard = if resolved.kind == Some(VolumeKind::ByteSplit) && resolved.volumes.len() > 1 {
        Some(crate::multipart::materialize_byte_split_to_temp(
            &resolved.volumes,
            cancellation,
            None,
        )?)
    } else {
        None
    };
    let effective_path = temp_guard
        .as_ref()
        .map(|g| g.path.as_path())
        .unwrap_or(resolved.entry_path.as_path());
    let open_path = rar_compatible_path(effective_path);
    let has_password = options.password.as_ref().is_some_and(|p| !p.is_empty());

    // Pre-scan entries to detect encryption, ZipSlip, and total bytes/files cleanly before writing.
    let mut total_bytes = 0u64;
    let mut total_files = 0usize;
    let mut list_archive = if let Some(ref pw) = options.password {
        unrar::Archive::with_password(&open_path, pw)
    } else {
        unrar::Archive::new(&open_path)
    }
    .open_for_listing()
    .map_err(|e| map_unrar_error(e, has_password))?;

    while let Some(header) = list_archive
        .read_header()
        .map_err(|e| map_unrar_error(e, has_password))?
    {
        check_cancelled(cancellation)?;
        let entry = header.entry();
        if entry.is_encrypted() && !has_password {
            return Err(ArchiveError::PasswordRequired);
        }
        let is_dir = entry.is_directory();
        let _ = sanitize_path_buf(&entry.filename, is_dir)?;
        if !is_dir {
            total_bytes = total_bytes.saturating_add(entry.unpacked_size);
            total_files += 1;
        }
        list_archive = header
            .skip()
            .map_err(|e| map_unrar_error(e, has_password))?;
    }

    let stem = resolved.display_stem.clone();
    let (_base_dir, target_dir) = prepare_target_dirs(&resolved.entry_path, &stem, options)?;

    let op_id = operation_id
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("unzip-{}", fastrand::u64(..)));
    let progress = SharedProgress::new(op_id, stem, total_bytes, total_files, progress_tx);
    progress.send_immediate(OperationStage::Extracting, None);

    let mut proc_archive = if let Some(ref pw) = options.password {
        unrar::Archive::with_password(&open_path, pw)
    } else {
        unrar::Archive::new(&open_path)
    }
    .open_for_processing()
    .map_err(|e| map_unrar_error(e, has_password))?;

    let mut verified_dirs = HashSet::new();
    verified_dirs.insert(target_dir.clone());
    let mut bytes_extracted = 0u64;
    let mut files_extracted = 0usize;

    while let Some(header) = proc_archive
        .read_header()
        .map_err(|e| map_unrar_error(e, has_password))?
    {
        check_cancelled(cancellation)?;
        let entry = header.entry();
        if entry.is_encrypted() && !has_password {
            return Err(ArchiveError::PasswordRequired);
        }
        let is_dir = entry.is_directory();
        let unpacked_size = entry.unpacked_size;
        let raw_filename = entry.filename.clone();
        let Some(rel_path) = sanitize_path_buf(&raw_filename, is_dir)? else {
            proc_archive = header
                .skip()
                .map_err(|e| map_unrar_error(e, has_password))?;
            continue;
        };

        if is_dir {
            ensure_safe_dir_tree(&target_dir, &[rel_path.as_path()])?;
            let mut cur = target_dir.clone();
            for comp in rel_path.components() {
                cur.push(comp);
                verified_dirs.insert(cur.clone());
            }
            proc_archive = header
                .skip()
                .map_err(|e| map_unrar_error(e, has_password))?;
            continue;
        }

        ensure_parent_dir_safe(&target_dir, &rel_path, &mut verified_dirs)?;
        let base_out = target_dir.join(&rel_path);
        let out_path = collision_safe_path_only(&base_out);
        let extract_dest = if out_path.as_os_str().as_encoded_bytes().len() < 255 {
            strip_extended_prefix(&out_path)
        } else {
            out_path.clone()
        };
        let rel_str = rel_path.to_string_lossy().into_owned();

        proc_archive = match header.extract_to(&extract_dest) {
            Ok(next) => next,
            Err(e) => {
                let _ = std::fs::remove_file(&extract_dest);
                return Err(map_unrar_error(e, has_password));
            }
        };

        if !options.keep_mtime {
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&extract_dest) {
                let _ = f.set_times(FileTimes::new().set_modified(SystemTime::now()));
            }
        }

        bytes_extracted = bytes_extracted.saturating_add(unpacked_size);
        files_extracted += 1;
        progress.add_bytes_and_report_lazy(unpacked_size, OperationStage::Extracting, || {
            Some(rel_str.clone())
        });
        progress.inc_files_and_report_lazy(OperationStage::Extracting, || Some(rel_str));
    }

    // Clean up any temp concatenated file before deleting source volumes.
    // (`proc_archive` was already consumed and dropped by `read_header()` returning `None`.)
    drop(temp_guard);

    Ok(finish_extraction(
        &resolved.volumes,
        &target_dir,
        options,
        &progress,
        bytes_extracted,
        files_extracted,
        total_files,
        start_time,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::extract_archive;
    use std::io::Write;
    use tempfile::tempdir;

    #[test]
    fn test_format_detection_and_stems() {
        assert_eq!(detect_archive_format(Path::new("foo.zip")), Some(ArchiveFormat::Zip));
        assert_eq!(detect_archive_format(Path::new("beatmap.osz")), Some(ArchiveFormat::Zip));
        assert_eq!(detect_archive_format(Path::new("skin.osk")), Some(ArchiveFormat::Zip));
        assert_eq!(detect_archive_format(Path::new("map.qp")), Some(ArchiveFormat::Zip));
        assert_eq!(detect_archive_format(Path::new("skin.qs")), Some(ArchiveFormat::Zip));
        assert_eq!(detect_archive_format(Path::new("a.rar")), Some(ArchiveFormat::Rar));
        assert_eq!(detect_archive_format(Path::new("a.7z")), Some(ArchiveFormat::SevenZ));
        assert_eq!(detect_archive_format(Path::new("a.tar.gz")), Some(ArchiveFormat::TarGz));
        assert_eq!(detect_archive_format(Path::new("a.tgz")), Some(ArchiveFormat::TarGz));
        assert_eq!(detect_archive_format(Path::new("a.tar.bz2")), Some(ArchiveFormat::TarBz2));
        assert_eq!(detect_archive_format(Path::new("a.tar.xz")), Some(ArchiveFormat::TarXz));
        assert_eq!(detect_archive_format(Path::new("a.tar.zst")), Some(ArchiveFormat::TarZst));
        assert_eq!(archive_display_stem(Path::new("proj.tar.gz"), ArchiveFormat::TarGz), "proj");
        assert_eq!(archive_display_stem(Path::new("proj.tgz"), ArchiveFormat::TarGz), "proj");
        assert_eq!(archive_display_stem(Path::new("proj.tar.bz2"), ArchiveFormat::TarBz2), "proj");
        assert_eq!(archive_display_stem(Path::new("proj.tar.xz"), ArchiveFormat::TarXz), "proj");
        assert_eq!(archive_display_stem(Path::new("proj.tar.zst"), ArchiveFormat::TarZst), "proj");
    }

    fn build_tar_bytes(rel_path: &str, payload: &[u8]) -> Vec<u8> {
        let mut tar_buf = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_buf);
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, rel_path, payload).unwrap();
            builder.finish().unwrap();
        }
        tar_buf
    }

    #[test]
    fn test_tar_compound_formats_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let payload = b"native speed multi-format payload 12345";
        let tar_bytes = build_tar_bytes("nested/hello.txt", payload);

        let tar_p = dir.path().join("sample.tar");
        std::fs::write(&tar_p, &tar_bytes)?;

        let tgz_p = dir.path().join("sample.tar.gz");
        {
            let mut enc = flate2::write::GzEncoder::new(std::fs::File::create(&tgz_p)?, flate2::Compression::fast());
            enc.write_all(&tar_bytes)?;
            enc.finish()?;
        }

        let tbz_p = dir.path().join("sample.tar.bz2");
        {
            let mut enc = bzip2::write::BzEncoder::new(std::fs::File::create(&tbz_p)?, bzip2::Compression::fast());
            enc.write_all(&tar_bytes)?;
            enc.finish()?;
        }

        let txz_p = dir.path().join("sample.tar.xz");
        {
            let mut enc = xz2::write::XzEncoder::new(std::fs::File::create(&txz_p)?, 1);
            enc.write_all(&tar_bytes)?;
            enc.finish()?;
        }

        let tzst_p = dir.path().join("sample.tar.zst");
        {
            let mut enc = zstd::stream::write::Encoder::new(std::fs::File::create(&tzst_p)?, 1)?;
            enc.write_all(&tar_bytes)?;
            enc.finish()?;
        }

        for (archive, folder) in [
            (&tar_p, "out_tar"),
            (&tgz_p, "out_tgz"),
            (&tbz_p, "out_tbz"),
            (&txz_p, "out_txz"),
            (&tzst_p, "out_tzst"),
        ] {
            let dest = dir.path().join(folder);
            let opts = UnzipOptions {
                keep_top_dir: false,
                destination_dir: Some(dest.clone()),
                ..Default::default()
            };
            let res = extract_archive(archive, &opts, None, None)?;
            assert_eq!(res.files_extracted, 1);
            assert_eq!(std::fs::read(dest.join("nested/hello.txt"))?, payload);
        }

        let single_gz = dir.path().join("notes.txt.gz");
        {
            let mut enc = flate2::write::GzEncoder::new(std::fs::File::create(&single_gz)?, flate2::Compression::fast());
            enc.write_all(b"plain gz text")?;
            enc.finish()?;
        }
        let dest_single = dir.path().join("out_single_gz");
        extract_archive(&single_gz, &UnzipOptions { keep_top_dir: false, destination_dir: Some(dest_single.clone()), ..Default::default() }, None, None)?;
        assert_eq!(std::fs::read(dest_single.join("notes.txt"))?, b"plain gz text");

        let renamed_tar_gz = dir.path().join("sneaky.gz");
        std::fs::copy(&tgz_p, &renamed_tar_gz)?;
        let dest_sneaky = dir.path().join("out_sneaky");
        extract_archive(&renamed_tar_gz, &UnzipOptions { keep_top_dir: false, destination_dir: Some(dest_sneaky.clone()), ..Default::default() }, None, None)?;
        assert_eq!(std::fs::read(dest_sneaky.join("nested/hello.txt"))?, payload);

        Ok(())
    }

    #[test]
    fn test_tar_zip_slip_rejected() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let mut tar_buf = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_buf);
            let payload = b"evil";
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o644);
            let name_bytes = b"../escape.txt";
            header.as_gnu_mut().unwrap().name[..name_bytes.len()].copy_from_slice(name_bytes);
            header.set_cksum();
            builder.append(&header, &payload[..]).unwrap();
            builder.finish().unwrap();
        }
        let tar_p = dir.path().join("slip.tar");
        std::fs::write(&tar_p, &tar_buf)?;
        let err = extract_archive(
            &tar_p,
            &UnzipOptions {
                keep_top_dir: false,
                destination_dir: Some(dir.path().join("out_slip")),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, ArchiveError::ZipSlipDetected(_)), "got {err:?}");
        Ok(())
    }

    #[test]
    fn test_7z_and_encrypted_zip_passwords() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;

        let src_dir = dir.path().join("src7z");
        std::fs::create_dir_all(&src_dir)?;
        std::fs::write(src_dir.join("secret.txt"), b"top secret 7z")?;
        let arc_7z = dir.path().join("secret.7z");
        sevenz_rust2::compress_to_path_encrypted(&src_dir, &arc_7z, "pw123".into())?;

        let err_no_pw = extract_archive(&arc_7z, &UnzipOptions { keep_top_dir: false, destination_dir: Some(dir.path().join("o1")), ..Default::default() }, None, None).unwrap_err();
        assert!(matches!(err_no_pw, ArchiveError::PasswordRequired | ArchiveError::WrongPassword), "got {err_no_pw:?}");

        let err_bad = extract_archive(&arc_7z, &UnzipOptions { keep_top_dir: false, destination_dir: Some(dir.path().join("o2")), password: Some("wrong".into()), ..Default::default() }, None, None).unwrap_err();
        assert!(matches!(err_bad, ArchiveError::WrongPassword), "got {err_bad:?}");

        let out_7z = dir.path().join("out_7z");
        extract_archive(&arc_7z, &UnzipOptions { keep_top_dir: false, destination_dir: Some(out_7z.clone()), password: Some("pw123".into()), ..Default::default() }, None, None)?;
        assert_eq!(std::fs::read(out_7z.join("secret.txt"))?, b"top secret 7z");

        let arc_zip = dir.path().join("secret.zip");
        {
            let f = std::fs::File::create(&arc_zip)?;
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .with_aes_encryption(zip::AesMode::Aes256, "zip-pw");
            zw.start_file("msg.txt", opts)?;
            zw.write_all(b"encrypted zip data")?;
            zw.finish()?;
        }
        let err_z_no = extract_archive(&arc_zip, &UnzipOptions { keep_top_dir: false, destination_dir: Some(dir.path().join("z1")), ..Default::default() }, None, None).unwrap_err();
        assert!(matches!(err_z_no, ArchiveError::PasswordRequired), "got {err_z_no:?}");

        let err_z_bad = extract_archive(&arc_zip, &UnzipOptions { keep_top_dir: false, destination_dir: Some(dir.path().join("z2")), password: Some("nope".into()), ..Default::default() }, None, None).unwrap_err();
        assert!(matches!(err_z_bad, ArchiveError::WrongPassword), "got {err_z_bad:?}");

        let out_zip = dir.path().join("out_zip");
        extract_archive(&arc_zip, &UnzipOptions { keep_top_dir: false, destination_dir: Some(out_zip.clone()), password: Some("zip-pw".into()), ..Default::default() }, None, None)?;
        assert_eq!(std::fs::read(out_zip.join("msg.txt"))?, b"encrypted zip data");

        Ok(())
    }
}
