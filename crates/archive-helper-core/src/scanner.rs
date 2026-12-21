use crate::error::ArchiveError;
use crate::fs::{clean_path_components, filter_redundant_sources, is_same_or_child_path};
#[cfg(windows)]
use rayon::prelude::*;
#[cfg(windows)]
use std::ffi::{OsStr, OsString};
#[cfg(windows)]
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::sync::Mutex;
#[cfg(windows)]
use std::time::{Duration, UNIX_EPOCH};
use std::time::SystemTime;

#[cfg(windows)]
use windows_sys::Win32::Foundation::{
    ERROR_NO_MORE_FILES, FILETIME, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FIND_FIRST_EX_LARGE_FETCH,
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
    GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA, WIN32_FIND_DATAW,
};

/// Predicted or designated archive extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ArchiveExtension {
    Zip,
    Osz,
    Osk,
    Qp,
    Qs,
}

impl ArchiveExtension {
    pub fn as_str(&self) -> &'static str {
        match self {
            ArchiveExtension::Zip => ".zip",
            ArchiveExtension::Osz => ".osz",
            ArchiveExtension::Osk => ".osk",
            ArchiveExtension::Qp => ".qp",
            ArchiveExtension::Qs => ".qs",
        }
    }
}

impl std::fmt::Display for ArchiveExtension {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// A discovered file or directory entry to be added to an archive.
#[derive(Debug, Clone)]
pub struct DiscoveredEntry {
    /// Full path on disk
    pub disk_path: PathBuf,
    /// POSIX path within the zip archive (e.g. "folder/sub/file.txt" or "folder/")
    pub archive_path: String,
    /// Whether this entry is a directory
    pub is_dir: bool,
    /// Uncompressed file size in bytes
    pub size: u64,
    /// Last modified time
    pub modified: Option<SystemTime>,
}

/// Comprehensive pre-scan metadata for archive creation.
#[derive(Debug, Clone)]
pub struct PreScanResult {
    /// Discovered entries in deterministic order
    pub entries: Vec<DiscoveredEntry>,
    /// Total bytes across all regular files
    pub total_bytes: u64,
    /// Total number of regular files
    pub total_files: usize,
    /// Total number of directories
    pub total_dirs: usize,
    /// Highest last modified timestamp found among entries
    pub max_modified: Option<SystemTime>,
    /// Predicted archive extension based on file types
    pub predicted_extension: ArchiveExtension,
    /// The computed root directory for the selection
    pub selection_root: Option<PathBuf>,
}

/// Pre-scans source items (files and directories) and prepares an entry manifest.
pub fn scan_sources(sources: &[PathBuf], predict_ext: bool) -> Result<PreScanResult, ArchiveError> {
    if sources.is_empty() {
        return Err(ArchiveError::EmptySource);
    }

    let filtered_sources = if sources.len() == 1 {
        vec![crate::fs::clean_path_components(&sources[0])]
    } else {
        filter_redundant_sources(sources)
    };
    if filtered_sources.is_empty() {
        return Err(ArchiveError::EmptySource);
    }

    #[cfg(not(windows))]
    for src in &filtered_sources {
        let norm_src = crate::fs::normalize_extended_path(src);
        if !norm_src.exists() {
            return Err(ArchiveError::SourceNotFound(src.clone()));
        }
    }

    let selection_root = compute_selection_root(&filtered_sources);
    let mut entries = Vec::new();
    let mut total_bytes = 0u64;
    let mut total_files = 0usize;
    let mut total_dirs = 0usize;
    let mut max_modified: Option<SystemTime> = None;
    let mut detector = ExtensionDetector::default();

    let is_multi_source = filtered_sources.len() > 1;

    #[cfg(windows)]
    {
        for src in &filtered_sources {
            let win32_wide = to_win32_extended_wide(src);
            let mut win32_z = Vec::with_capacity(win32_wide.len() + 1);
            win32_z.extend_from_slice(&win32_wide);
            win32_z.push(0);

            let mut attr_data: WIN32_FILE_ATTRIBUTE_DATA = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                GetFileAttributesExW(
                    win32_z.as_ptr(),
                    GetFileExInfoStandard,
                    (&raw mut attr_data).cast(),
                )
            };
            if ok == 0 {
                return Err(ArchiveError::SourceNotFound(src.clone()));
            }

            let file_name = src
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "entry".to_string());

            let is_dir = (attr_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
            if is_dir {
                let mut source_entries = Vec::new();
                if is_multi_source {
                    let dir_archive_path = format!("{}/", file_name);
                    source_entries.push(DiscoveredEntry {
                        disk_path: src.clone(),
                        archive_path: dir_archive_path,
                        is_dir: true,
                        size: 0,
                        modified: filetime_to_system_time(attr_data.ftLastWriteTime),
                    });
                    total_dirs += 1;
                }

                let root_rel = if is_multi_source {
                    file_name
                } else {
                    String::new()
                };

                let shared = Mutex::new(Vec::<WorkerAccum>::new());
                let root_item = DirWorkItem {
                    disk_path: src.clone(),
                    win32_wide,
                    rel_prefix: root_rel,
                };

                rayon::in_place_scope(|scope| {
                    scan_dir_worker(scope, root_item, &shared, predict_ext);
                });

                let batches = shared.into_inner().unwrap_or_else(|e| e.into_inner());
                let extra_count: usize = batches.iter().map(|b| b.entries.len()).sum();
                source_entries.reserve(extra_count);

                for batch in batches {
                    total_bytes += batch.total_bytes;
                    total_files += batch.total_files;
                    total_dirs += batch.total_dirs;
                    detector.merge(&batch.detector);
                    if let Some(m) = batch.max_modified {
                        max_modified = Some(match max_modified {
                            Some(cur) => cur.max(m),
                            None => m,
                        });
                    }
                    source_entries.extend(batch.entries);
                }

                if source_entries.len() >= 2048 {
                    source_entries.par_sort_unstable_by(|a, b| a.archive_path.cmp(&b.archive_path));
                } else {
                    source_entries.sort_unstable_by(|a, b| a.archive_path.cmp(&b.archive_path));
                }
                entries.extend(source_entries);
            } else {
                if src
                    .file_name()
                    .is_some_and(is_archive_helper_temp_os_name)
                {
                    continue;
                }

                let size =
                    ((attr_data.nFileSizeHigh as u64) << 32) | (attr_data.nFileSizeLow as u64);
                let modified = filetime_to_system_time(attr_data.ftLastWriteTime);
                if let Some(m) = modified {
                    max_modified = Some(match max_modified {
                        Some(cur) => cur.max(m),
                        None => m,
                    });
                }

                total_bytes += size;
                total_files += 1;

                if predict_ext {
                    detector.observe_root_file(file_name.as_bytes(), src);
                }

                entries.push(DiscoveredEntry {
                    disk_path: src.clone(),
                    archive_path: file_name,
                    is_dir: false,
                    size,
                    modified,
                });
            }
        }
    }

    #[cfg(not(windows))]
    {
        for src in &filtered_sources {
            let meta = match std::fs::metadata(src) {
                Ok(m) => m,
                Err(_) => continue,
            };

            let file_name = src
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "entry".to_string());

            if meta.is_dir() {
                let walker = walkdir::WalkDir::new(src).follow_links(false);

                if is_multi_source {
                    let dir_archive_path = format!("{}/", file_name);
                    entries.push(DiscoveredEntry {
                        disk_path: src.clone(),
                        archive_path: dir_archive_path,
                        is_dir: true,
                        size: 0,
                        modified: meta.modified().ok(),
                    });
                    total_dirs += 1;
                }

                for entry_res in walker {
                    let entry = match entry_res {
                        Ok(e) => e,
                        Err(_) => continue,
                    };

                    let entry_path = entry.path();
                    if entry_path == *src {
                        continue;
                    }

                    if crate::journal::is_archive_helper_temp_file(entry_path) {
                        continue;
                    }

                    let entry_meta = match entry.metadata() {
                        Ok(m) => m,
                        Err(_) => continue,
                    };

                    let rel_path = match entry_path.strip_prefix(src) {
                        Ok(rel) => rel,
                        Err(_) => continue,
                    };

                    let rel_str = rel_path
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/");

                    let is_dir = entry_meta.is_dir();
                    let archive_path = if is_multi_source {
                        if is_dir {
                            format!("{}/{}/", file_name, rel_str)
                        } else {
                            format!("{}/{}", file_name, rel_str)
                        }
                    } else if is_dir {
                        format!("{}/", rel_str)
                    } else {
                        rel_str.clone()
                    };

                    let size = if is_dir { 0 } else { entry_meta.len() };
                    let modified = entry_meta.modified().ok();

                    if let Some(m) = modified {
                        max_modified = Some(match max_modified {
                            Some(cur) => cur.max(m),
                            None => m,
                        });
                    }

                    if !is_dir {
                        total_bytes += size;
                        total_files += 1;

                        if predict_ext && !archive_path.contains('/') {
                            detector.observe_root_file(archive_path.as_bytes(), entry_path);
                        }
                    } else {
                        total_dirs += 1;
                    }

                    entries.push(DiscoveredEntry {
                        disk_path: entry_path.to_path_buf(),
                        archive_path,
                        is_dir,
                        size,
                        modified,
                    });
                }
            } else {
                if crate::journal::is_archive_helper_temp_file(src) {
                    continue;
                }

                let size = meta.len();
                let modified = meta.modified().ok();
                if let Some(m) = modified {
                    max_modified = Some(match max_modified {
                        Some(cur) => cur.max(m),
                        None => m,
                    });
                }

                total_bytes += size;
                total_files += 1;

                if predict_ext {
                    detector.observe_root_file(file_name.as_bytes(), src);
                }

                entries.push(DiscoveredEntry {
                    disk_path: src.clone(),
                    archive_path: file_name,
                    is_dir: false,
                    size,
                    modified,
                });
            }
        }
    }

    let predicted_extension = detector.predicted_extension(predict_ext);

    Ok(PreScanResult {
        entries,
        total_bytes,
        total_files,
        total_dirs,
        max_modified,
        predicted_extension,
        selection_root,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SkinIniKind {
    Osu,
    Quaver,
}

#[derive(Default)]
struct ExtensionDetector {
    has_osu: bool,
    has_qua: bool,
    has_osu_skin_ini: bool,
    has_quaver_skin_ini: bool,
    has_hitcircle: bool,
    has_skin_companion: bool,
}

impl ExtensionDetector {
    fn observe_root_file(&mut self, name_bytes: &[u8], disk_path: &Path) {
        if !self.has_osu && ends_with_ignore_ascii_case(name_bytes, b".osu") {
            if is_valid_osu_beatmap_file(disk_path) {
                self.has_osu = true;
            }
            return;
        }
        if !self.has_qua && ends_with_ignore_ascii_case(name_bytes, b".qua") {
            if is_valid_quaver_map_file(disk_path) {
                self.has_qua = true;
            }
            return;
        }
        if self.has_osu || self.has_qua {
            return;
        }
        if !self.has_osu_skin_ini
            && !self.has_quaver_skin_ini
            && name_bytes.eq_ignore_ascii_case(b"skin.ini")
        {
            match detect_skin_ini_kind_file(disk_path) {
                Some(SkinIniKind::Osu) => self.has_osu_skin_ini = true,
                Some(SkinIniKind::Quaver) => self.has_quaver_skin_ini = true,
                None => {}
            }
            return;
        }
        if !self.has_osu_skin_ini && !self.has_quaver_skin_ini {
            if name_bytes.eq_ignore_ascii_case(b"hitcircle.png")
                || name_bytes.eq_ignore_ascii_case(b"hitcircle@2x.png")
            {
                self.has_hitcircle = true;
            } else if name_bytes.eq_ignore_ascii_case(b"approachcircle.png")
                || name_bytes.eq_ignore_ascii_case(b"approachcircle@2x.png")
                || name_bytes.eq_ignore_ascii_case(b"hitcircleoverlay.png")
                || name_bytes.eq_ignore_ascii_case(b"hitcircleoverlay@2x.png")
                || name_bytes.eq_ignore_ascii_case(b"scorebar-bg.png")
                || name_bytes.eq_ignore_ascii_case(b"scorebar-bg@2x.png")
                || name_bytes.eq_ignore_ascii_case(b"spinner-approachcircle.png")
                || name_bytes.eq_ignore_ascii_case(b"spinner-approachcircle@2x.png")
            {
                self.has_skin_companion = true;
            }
        }
    }

    fn merge(&mut self, other: &Self) {
        self.has_osu |= other.has_osu;
        self.has_qua |= other.has_qua;
        self.has_osu_skin_ini |= other.has_osu_skin_ini;
        self.has_quaver_skin_ini |= other.has_quaver_skin_ini;
        self.has_hitcircle |= other.has_hitcircle;
        self.has_skin_companion |= other.has_skin_companion;
    }

    fn predicted_extension(&self, predict_ext: bool) -> ArchiveExtension {
        if !predict_ext {
            return ArchiveExtension::Zip;
        }
        if self.has_osu {
            ArchiveExtension::Osz
        } else if self.has_qua {
            ArchiveExtension::Qp
        } else if self.has_osu_skin_ini || (self.has_hitcircle && self.has_skin_companion) {
            ArchiveExtension::Osk
        } else if self.has_quaver_skin_ini {
            ArchiveExtension::Qs
        } else {
            ArchiveExtension::Zip
        }
    }
}

#[inline]
fn ends_with_ignore_ascii_case(haystack: &[u8], suffix: &[u8]) -> bool {
    haystack.len() >= suffix.len()
        && haystack[haystack.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

fn read_prefix_bytes(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut file = crate::fs::open_resilient_read(path).ok()?;
    let mut buf = vec![0u8; max_bytes];
    let mut read_total = 0usize;
    while read_total < max_bytes {
        match file.read(&mut buf[read_total..]) {
            Ok(0) => break,
            Ok(n) => read_total += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    buf.truncate(read_total);
    Some(buf)
}

fn decode_ini_text(raw: &[u8]) -> std::borrow::Cow<'_, str> {
    if let Some(rest) = raw.strip_prefix(&[0xFF, 0xFE]) {
        let (chunks, _) = rest.as_chunks::<2>();
        let units: Vec<u16> = chunks.iter().map(|&c| u16::from_le_bytes(c)).collect();
        std::borrow::Cow::Owned(String::from_utf16_lossy(&units))
    } else if let Some(rest) = raw.strip_prefix(&[0xFE, 0xFF]) {
        let (chunks, _) = rest.as_chunks::<2>();
        let units: Vec<u16> = chunks.iter().map(|&c| u16::from_be_bytes(c)).collect();
        std::borrow::Cow::Owned(String::from_utf16_lossy(&units))
    } else if let Some(rest) = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(rest)
    } else {
        String::from_utf8_lossy(raw)
    }
}

fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.len() > haystack.len() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

fn is_valid_osu_beatmap_bytes(raw: &[u8]) -> bool {
    let text = decode_ini_text(raw);
    let trimmed = text.trim_start_matches(['\u{FEFF}', ' ', '\t', '\r', '\n']);
    let head = trimmed.as_bytes();
    const MAGIC: &[u8] = b"osu file format v";
    if head.len() >= MAGIC.len() && head[..MAGIC.len()].eq_ignore_ascii_case(MAGIC) {
        return true;
    }
    let has_general = text
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case("[General]"));
    if !has_general {
        return false;
    }
    text.lines().any(|line| {
        let s = line.trim();
        s.eq_ignore_ascii_case("[Metadata]")
            || s.eq_ignore_ascii_case("[Difficulty]")
            || s.eq_ignore_ascii_case("[TimingPoints]")
            || s.eq_ignore_ascii_case("[HitObjects]")
            || (s.len() >= 14 && s.as_bytes()[..14].eq_ignore_ascii_case(b"AudioFilename:"))
    })
}

fn is_valid_osu_beatmap_file(path: &Path) -> bool {
    let Some(raw) = read_prefix_bytes(path, 4096) else {
        return false;
    };
    is_valid_osu_beatmap_bytes(&raw)
}

fn is_valid_quaver_map_bytes(raw: &[u8]) -> bool {
    let text = decode_ini_text(raw);
    let mut has_audio_file = false;
    let mut has_mode = false;
    let mut has_structure = false;

    for raw_line in text.lines().take(120) {
        let s = raw_line.trim();
        if s.starts_with("AudioFile:") {
            has_audio_file = true;
        } else if let Some(rest) = s.strip_prefix("Mode:") {
            let mode = rest.trim();
            if mode.starts_with("Keys") {
                has_mode = true;
            }
        } else if s.starts_with("TimingPoints:")
            || s.starts_with("HitObjects:")
            || s.starts_with("DifficultyName:")
            || s.starts_with("MapSetId:")
            || s.starts_with("Creator:")
        {
            has_structure = true;
        }
        if has_audio_file && has_mode && has_structure {
            return true;
        }
    }
    false
}

fn is_valid_quaver_map_file(path: &Path) -> bool {
    let Some(raw) = read_prefix_bytes(path, 4096) else {
        return false;
    };
    is_valid_quaver_map_bytes(&raw)
}

fn is_valid_ini_key(key: &str) -> bool {
    let k = key.trim();
    if k.is_empty() || k.len() > 40 {
        return false;
    }
    let mut bytes = k.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b' ')
}

fn is_known_osu_skin_key(key: &str) -> bool {
    let k = key.trim().to_ascii_lowercase();
    matches!(
        k.as_str(),
        "name"
            | "author"
            | "version"
            | "animationframerate"
            | "allowsliderballtint"
            | "cursorcentre"
            | "cursorexpand"
            | "cursorrotate"
            | "cursortrailrotate"
            | "hitcircleoverlayabovenumber"
            | "layeredhitsounds"
            | "sliderballflip"
            | "sliderballframes"
            | "sliderstyle"
            | "spinnerfadeplayfield"
            | "spinnerfrequency"
            | "spinnernoblink"
            | "hitcircleprefix"
            | "scoreprefix"
            | "comboprefix"
            | "keys"
            | "columnwidth"
            | "columnstart"
            | "columnlinecolor"
            | "hitposition"
            | "scoreposition"
            | "comboposition"
            | "upsidedown"
            | "judgementline"
            | "specialstyle"
            | "comborandom"
            | "slidertrackoverride"
            | "sliderborder"
            | "songselectactive"
            | "songselectinactive"
            | "menuglow"
            | "inputoverlaytext"
    ) || k.starts_with("combo")
        || k.starts_with("noteimage")
        || k.starts_with("keyimage")
        || k.starts_with("stage")
}

fn is_known_quaver_skin_key(key: &str) -> bool {
    let k = key.trim().to_ascii_lowercase();
    matches!(
        k.as_str(),
        "name"
            | "author"
            | "version"
            | "defaultskin"
            | "columnsize"
            | "columnalignment"
            | "hitposoffsety"
            | "receptorposoffsety"
            | "drawlongnoteend"
            | "notepadding"
            | "stagereceptorpadding"
            | "centercursor"
            | "colorobjectsbysnapdistance"
            | "backgroundlinecolor"
            | "foregroundlinecolor"
            | "bgmaskalpha"
    )
}

fn detect_skin_ini_kind_bytes(raw: &[u8]) -> Option<SkinIniKind> {
    let text = decode_ini_text(raw);
    let mut has_osu_section = false;
    let mut has_quaver_section = false;
    let mut colon_kv = 0usize;
    let mut eq_kv = 0usize;
    let mut osu_key_hits = 0usize;
    let mut quaver_key_hits = 0usize;

    for raw_line in text.lines().take(300) {
        let s = raw_line.trim();
        if s.is_empty() || s.starts_with("//") || s.startswith_or_comment() {
            continue;
        }
        if contains_ascii_ignore_case(s, "[general]") {
            has_osu_section = true;
            has_quaver_section = true;
            continue;
        }
        if contains_ascii_ignore_case(s, "[colours]")
            || contains_ascii_ignore_case(s, "[fonts]")
            || contains_ascii_ignore_case(s, "[mania]")
            || contains_ascii_ignore_case(s, "[catchthebeat]")
        {
            has_osu_section = true;
            continue;
        }
        if s.eq_ignore_ascii_case("[4k]")
            || s.eq_ignore_ascii_case("[7k]")
            || s.eq_ignore_ascii_case("[menuborder]")
            || s.eq_ignore_ascii_case("[customize]")
        {
            has_quaver_section = true;
            continue;
        }
        if s.starts_with('[') && s.ends_with(']') {
            continue;
        }

        let colon_pos = s.find(':');
        let eq_pos = s.find('=');
        match (colon_pos, eq_pos) {
            (Some(c), None) => {
                let key = &s[..c];
                if is_valid_ini_key(key) {
                    colon_kv += 1;
                    if is_known_osu_skin_key(key) {
                        osu_key_hits += 1;
                    }
                }
            }
            (Some(c), Some(e)) if c < e => {
                let key = &s[..c];
                if is_valid_ini_key(key) {
                    colon_kv += 1;
                    if is_known_osu_skin_key(key) {
                        osu_key_hits += 1;
                    }
                }
            }
            (Some(_), Some(e)) | (None, Some(e)) => {
                let key = &s[..e];
                if is_valid_ini_key(key) {
                    eq_kv += 1;
                    if is_known_quaver_skin_key(key) {
                        quaver_key_hits += 1;
                    }
                }
            }
            (None, None) => {}
        }
    }

    if (colon_kv > 0 && eq_kv == 0)
        || (colon_kv >= 2 && osu_key_hits >= 1)
        || (has_osu_section && colon_kv > eq_kv)
    {
        return Some(SkinIniKind::Osu);
    }

    if eq_kv > colon_kv && (has_quaver_section || quaver_key_hits >= 2) {
        return Some(SkinIniKind::Quaver);
    }

    None
}

trait CommentLineExt {
    fn startswith_or_comment(&self) -> bool;
}

impl CommentLineExt for str {
    #[inline]
    fn startswith_or_comment(&self) -> bool {
        self.starts_with(';') || self.starts_with('#')
    }
}

fn detect_skin_ini_kind_file(path: &Path) -> Option<SkinIniKind> {
    let raw = read_prefix_bytes(path, 16 * 1024)?;
    detect_skin_ini_kind_bytes(&raw)
}

#[cfg(windows)]
struct FindHandle(HANDLE);

#[cfg(windows)]
impl Drop for FindHandle {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE && !self.0.is_null() {
            // SAFETY: `self.0` is a valid search handle opened by `FindFirstFileExW`.
            unsafe {
                FindClose(self.0);
            }
        }
    }
}

#[cfg(windows)]
struct DirWorkItem {
    disk_path: PathBuf,
    win32_wide: Vec<u16>,
    rel_prefix: String,
}

#[cfg(windows)]
#[derive(Default)]
struct WorkerAccum {
    entries: Vec<DiscoveredEntry>,
    total_bytes: u64,
    total_files: usize,
    total_dirs: usize,
    max_modified: Option<SystemTime>,
    detector: ExtensionDetector,
}

#[cfg(windows)]
const ARCHIVE_HELPER_TMP_PREFIX_W: &[u16] = &[
    b'.' as u16, b'a' as u16, b'r' as u16, b'c' as u16, b'h' as u16, b'i' as u16, b'v' as u16,
    b'e' as u16, b'-' as u16, b'h' as u16, b'e' as u16, b'l' as u16, b'p' as u16, b'e' as u16,
    b'r' as u16, b'-' as u16,
];

#[cfg(windows)]
const ARCHIVE_HELPER_TMP_SUFFIX_W: &[u16] =
    &[b'.' as u16, b't' as u16, b'm' as u16, b'p' as u16];

#[cfg(windows)]
#[inline]
fn is_archive_helper_temp_wide(name_w: &[u16]) -> bool {
    name_w.len() >= ARCHIVE_HELPER_TMP_PREFIX_W.len() + ARCHIVE_HELPER_TMP_SUFFIX_W.len()
        && name_w.starts_with(ARCHIVE_HELPER_TMP_PREFIX_W)
        && name_w.ends_with(ARCHIVE_HELPER_TMP_SUFFIX_W)
}

#[cfg(windows)]
#[inline]
fn is_archive_helper_temp_os_name(name: &OsStr) -> bool {
    let bytes = name.as_encoded_bytes();
    bytes.len() >= 20 && bytes.starts_with(b".archive-helper-") && bytes.ends_with(b".tmp")
}

#[cfg(windows)]
#[inline]
fn filetime_to_system_time(ft: FILETIME) -> Option<SystemTime> {
    const WINDOWS_EPOCH_OFFSET_SECS: u64 = 11_644_473_600;
    const TICKS_PER_SEC: u64 = 10_000_000;

    let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    if ticks == 0 {
        return None;
    }

    let secs = ticks / TICKS_PER_SEC;
    let nanos = ((ticks % TICKS_PER_SEC) * 100) as u32;
    if secs >= WINDOWS_EPOCH_OFFSET_SECS {
        UNIX_EPOCH.checked_add(Duration::new(secs - WINDOWS_EPOCH_OFFSET_SECS, nanos))
    } else {
        let offset_ticks = WINDOWS_EPOCH_OFFSET_SECS * TICKS_PER_SEC - ticks;
        let back_secs = offset_ticks / TICKS_PER_SEC;
        let back_nanos = ((offset_ticks % TICKS_PER_SEC) * 100) as u32;
        UNIX_EPOCH.checked_sub(Duration::new(back_secs, back_nanos))
    }
}

#[cfg(windows)]
fn to_win32_extended_wide(path: &Path) -> Vec<u16> {
    let bytes = path.as_os_str().as_encoded_bytes();
    let abs = if bytes.starts_with(br"\\?\") || bytes.starts_with(br"\\.\") {
        path.to_path_buf()
    } else {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    };
    let cleaned = clean_path_components(&abs);

    let raw: Vec<u16> = cleaned
        .as_os_str()
        .encode_wide()
        .map(|ch| if ch == b'/' as u16 { b'\\' as u16 } else { ch })
        .collect();

    const WIN32_EXT_PREFIX: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    const WIN32_DEV_PREFIX: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'.' as u16, b'\\' as u16];
    const WIN32_UNC_PREFIX: [u16; 8] = [
        b'\\' as u16,
        b'\\' as u16,
        b'?' as u16,
        b'\\' as u16,
        b'U' as u16,
        b'N' as u16,
        b'C' as u16,
        b'\\' as u16,
    ];

    let mut wide = if raw.starts_with(&WIN32_EXT_PREFIX) || raw.starts_with(&WIN32_DEV_PREFIX) {
        raw
    } else if raw.starts_with(&[b'\\' as u16, b'\\' as u16]) {
        let mut buf = Vec::with_capacity(WIN32_UNC_PREFIX.len() + raw.len().saturating_sub(2));
        buf.extend_from_slice(&WIN32_UNC_PREFIX);
        buf.extend_from_slice(&raw[2..]);
        buf
    } else {
        let mut buf = Vec::with_capacity(WIN32_EXT_PREFIX.len() + raw.len());
        buf.extend_from_slice(&WIN32_EXT_PREFIX);
        buf.extend_from_slice(&raw);
        buf
    };

    let is_drive_prefix = wide.len() >= 6
        && wide.starts_with(&WIN32_EXT_PREFIX)
        && wide[4] <= 0x7F
        && (wide[4] as u8).is_ascii_alphabetic()
        && wide[5] == b':' as u16;

    if is_drive_prefix && wide.len() == 6 {
        wide.push(b'\\' as u16);
    } else {
        let min_len = if is_drive_prefix { 7 } else { 4 };
        while wide.len() > min_len && wide.last() == Some(&(b'\\' as u16)) {
            wide.pop();
        }
    }

    wide
}

#[cfg(windows)]
fn scan_dir_worker<'scope>(
    scope: &rayon::Scope<'scope>,
    first_dir: DirWorkItem,
    shared: &'scope Mutex<Vec<WorkerAccum>>,
    predict_ext: bool,
) {
    let mut acc = WorkerAccum::default();
    let mut cur = Some(first_dir);
    let mut pattern = Vec::with_capacity(260);

    while let Some(dir) = cur.take() {
        pattern.clear();
        pattern.extend_from_slice(&dir.win32_wide);
        if pattern.last() != Some(&(b'\\' as u16)) {
            pattern.push(b'\\' as u16);
        }
        pattern.push(b'*' as u16);
        pattern.push(0);

        let mut find_data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        let handle = unsafe {
            FindFirstFileExW(
                pattern.as_ptr(),
                FindExInfoBasic,
                (&raw mut find_data).cast(),
                FindExSearchNameMatch,
                std::ptr::null(),
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };

        if handle == INVALID_HANDLE_VALUE {
            continue;
        }

        let mut subdirs: Vec<DirWorkItem> = Vec::new();
        {
            let _guard = FindHandle(handle);

            loop {
                let c0 = find_data.cFileName[0];
                let c1 = find_data.cFileName[1];
                let is_dot_or_dotdot = (c0 == b'.' as u16 && c1 == 0)
                    || (c0 == b'.' as u16 && c1 == b'.' as u16 && find_data.cFileName[2] == 0);

                if !is_dot_or_dotdot {
                    let name_len = find_data
                        .cFileName
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(find_data.cFileName.len());
                    let name_w = &find_data.cFileName[..name_len];

                    if !is_archive_helper_temp_wide(name_w) {
                        let attrs = find_data.dwFileAttributes;
                        let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
                        let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0;

                        if !(is_dir && is_reparse) {
                            let prefix_len = if dir.rel_prefix.is_empty() {
                                0
                            } else {
                                dir.rel_prefix.len() + 1
                            };
                            let mut child_rel =
                                String::with_capacity(prefix_len + name_w.len() * 3 + usize::from(is_dir));
                            if !dir.rel_prefix.is_empty() {
                                child_rel.push_str(&dir.rel_prefix);
                                child_rel.push('/');
                            }
                            let name_start = child_rel.len();
                            let mut had_invalid_utf16 = false;
                            for decoded in std::char::decode_utf16(name_w.iter().copied()) {
                                match decoded {
                                    Ok(ch) => child_rel.push(ch),
                                    Err(_) => {
                                        had_invalid_utf16 = true;
                                        child_rel.push(char::REPLACEMENT_CHARACTER);
                                    }
                                }
                            }
                            let child_name_str = &child_rel[name_start..];

                            let mut child_disk = PathBuf::with_capacity(
                                dir.disk_path.as_os_str().len() + 1 + child_name_str.len(),
                            );
                            child_disk.push(&dir.disk_path);
                            if !had_invalid_utf16 {
                                child_disk.push(child_name_str);
                            } else {
                                child_disk.push(OsString::from_wide(name_w));
                            }

                            let modified = filetime_to_system_time(find_data.ftLastWriteTime);
                            if let Some(m) = modified {
                                acc.max_modified = Some(match acc.max_modified {
                                    Some(cur_max) => cur_max.max(m),
                                    None => m,
                                });
                            }

                            if is_dir {
                                let mut child_win32_wide =
                                    Vec::with_capacity(dir.win32_wide.len() + 1 + name_w.len());
                                child_win32_wide.extend_from_slice(&dir.win32_wide);
                                if child_win32_wide.last() != Some(&(b'\\' as u16)) {
                                    child_win32_wide.push(b'\\' as u16);
                                }
                                child_win32_wide.extend_from_slice(name_w);

                                let mut archive_path = child_rel.clone();
                                archive_path.push('/');

                                acc.total_dirs += 1;
                                acc.entries.push(DiscoveredEntry {
                                    disk_path: child_disk.clone(),
                                    archive_path,
                                    is_dir: true,
                                    size: 0,
                                    modified,
                                });

                                subdirs.push(DirWorkItem {
                                    disk_path: child_disk,
                                    win32_wide: child_win32_wide,
                                    rel_prefix: child_rel,
                                });
                            } else {
                                let size = ((find_data.nFileSizeHigh as u64) << 32)
                                    | (find_data.nFileSizeLow as u64);
                                acc.total_bytes += size;
                                acc.total_files += 1;

                                if predict_ext && dir.rel_prefix.is_empty() {
                                    acc.detector
                                        .observe_root_file(child_name_str.as_bytes(), &child_disk);
                                }

                                acc.entries.push(DiscoveredEntry {
                                    disk_path: child_disk,
                                    archive_path: child_rel,
                                    is_dir: false,
                                    size,
                                    modified,
                                });
                            }
                        }
                    }
                }

                let has_next = unsafe { FindNextFileW(handle, &raw mut find_data) };
                if has_next == 0 {
                    let err = unsafe { GetLastError() };
                    if err != ERROR_NO_MORE_FILES {
                        tracing::debug!(
                            "FindNextFileW ended with error {} in '{}'",
                            err,
                            dir.disk_path.display()
                        );
                    }
                    break;
                }
            }
        }

        if !subdirs.is_empty() {
            cur = subdirs.pop();
            for sub in subdirs {
                scope.spawn(move |s| {
                    scan_dir_worker(s, sub, shared, predict_ext);
                });
            }
        }
    }

    shared.lock().unwrap_or_else(|e| e.into_inner()).push(acc);
}

/// Computes the common ancestor directory for a slice of paths.
pub fn compute_selection_root(paths: &[PathBuf]) -> Option<PathBuf> {
    if paths.is_empty() {
        return None;
    }
    let first = clean_path_components(&paths[0]);
    let mut root = first.parent().map(|p| p.to_path_buf());

    for path in paths.iter().skip(1) {
        let clean = clean_path_components(path);
        let parent = clean.parent()?;
        while let Some(r) = &root {
            if is_same_or_child_path(parent, r) {
                break;
            }
            root = r.parent().map(|p| p.to_path_buf());
        }
        if root.is_none() {
            break;
        }
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use tempfile::tempdir;

    #[test]
    fn test_scan_and_predict_osu() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let beatmap_folder = dir.path().join("12345 Artist - Title");
        std::fs::create_dir(&beatmap_folder)?;

        let mut osu_file = File::create(beatmap_folder.join("song.osu"))?;
        osu_file.write_all(b"osu file format v14\n\n[General]\nMode: 0\n")?;
        osu_file.sync_all()?;
        drop(osu_file);

        let mut mp3_file = File::create(beatmap_folder.join("audio.mp3"))?;
        mp3_file.write_all(b"fake audio data")?;
        mp3_file.sync_all()?;
        drop(mp3_file);

        let result = scan_sources(&[beatmap_folder], true)?;
        assert_eq!(result.predicted_extension, ArchiveExtension::Osz);
        assert_eq!(result.total_files, 2);
        assert!(result.total_bytes > 0);
        Ok(())
    }

    #[test]
    fn test_scan_and_predict_osk() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let skin_folder = dir.path().join("CoolSkin");
        std::fs::create_dir(&skin_folder)?;

        let mut skin_ini = File::create(skin_folder.join("skin.ini"))?;
        skin_ini.write_all(b"[General]\nName: Cool\nAuthor: Tester\n")?;

        let result = scan_sources(&[skin_folder], true)?;
        assert_eq!(result.predicted_extension, ArchiveExtension::Osk);
        assert_eq!(result.total_files, 1);
        Ok(())
    }

    #[test]
    fn test_scan_nested_trees_and_multi_source() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let root_a = dir.path().join("Alpha");
        let sub_a = root_a.join("sub");
        let deep_a = sub_a.join("deep");
        std::fs::create_dir_all(&deep_a)?;
        std::fs::write(root_a.join("root.txt"), b"1234")?;
        std::fs::write(sub_a.join("mid.txt"), b"56789")?;
        std::fs::write(deep_a.join("leaf.bin"), b"abcdef")?;

        // Single-source scan: root dir itself is omitted from entries.
        let single = scan_sources(std::slice::from_ref(&root_a), true)?;
        assert_eq!(single.total_files, 3);
        assert_eq!(single.total_dirs, 2);
        assert_eq!(single.total_bytes, 4 + 5 + 6);
        assert!(single.max_modified.is_some());
        assert_eq!(single.predicted_extension, ArchiveExtension::Zip);
        assert_eq!(single.selection_root, Some(clean_path_components(dir.path())));

        let single_paths: Vec<&str> = single
            .entries
            .iter()
            .map(|e| e.archive_path.as_str())
            .collect();
        assert_eq!(
            single_paths,
            vec![
                "root.txt",
                "sub/",
                "sub/deep/",
                "sub/deep/leaf.bin",
                "sub/mid.txt",
            ]
        );
        for entry in &single.entries {
            assert!(entry.disk_path.exists());
        }

        // Multi-source scan: root dir entry is emitted and paths are prefixed.
        let root_b = dir.path().join("Beta.txt");
        std::fs::write(&root_b, b"xy")?;
        let multi = scan_sources(&[root_a, root_b], false)?;
        assert_eq!(multi.total_files, 4);
        assert_eq!(multi.total_dirs, 3);
        assert_eq!(multi.total_bytes, 17);
        assert_eq!(multi.selection_root, Some(clean_path_components(dir.path())));

        let multi_paths: Vec<&str> = multi
            .entries
            .iter()
            .map(|e| e.archive_path.as_str())
            .collect();
        assert_eq!(
            multi_paths,
            vec![
                "Alpha/",
                "Alpha/root.txt",
                "Alpha/sub/",
                "Alpha/sub/deep/",
                "Alpha/sub/deep/leaf.bin",
                "Alpha/sub/mid.txt",
                "Beta.txt",
            ]
        );
        Ok(())
    }

    #[test]
    fn test_scan_deterministic_ordering() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let root = dir.path().join("Tree");
        for d in ["z_dir", "a_dir", "m_dir/inner"] {
            std::fs::create_dir_all(root.join(d))?;
        }
        for (rel, content) in [
            ("z_file.txt", b"z" as &[u8]),
            ("a_file.txt", b"a"),
            ("z_dir/b.txt", b"zb"),
            ("z_dir/a.txt", b"za"),
            ("a_dir/c.txt", b"ac"),
            ("m_dir/inner/x.txt", b"mix"),
        ] {
            std::fs::write(root.join(rel), content)?;
        }

        let first = scan_sources(std::slice::from_ref(&root), false)?;
        let first_paths: Vec<String> = first.entries.iter().map(|e| e.archive_path.clone()).collect();

        let mut expected = first_paths.clone();
        expected.sort();
        assert_eq!(first_paths, expected);

        for _ in 0..5 {
            let run = scan_sources(std::slice::from_ref(&root), false)?;
            let run_paths: Vec<String> = run.entries.iter().map(|e| e.archive_path.clone()).collect();
            assert_eq!(run_paths, first_paths);
        }
        Ok(())
    }

    #[test]
    fn test_scan_excludes_archive_helper_temp_files() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let folder = dir.path().join("Work");
        let sub = folder.join("nested");
        std::fs::create_dir_all(&sub)?;

        std::fs::write(folder.join("keep.txt"), b"keep")?;
        std::fs::write(folder.join("regular.tmp"), b"regular")?;
        std::fs::write(folder.join(".archive-helper-abc123.tmp"), b"ignored-root")?;
        std::fs::write(sub.join(".archive-helper-999.tmp"), b"ignored-nested")?;
        std::fs::write(sub.join("also_keep.bin"), b"12")?;

        let res = scan_sources(&[folder], true)?;
        assert_eq!(res.total_files, 3);
        assert_eq!(res.total_bytes, 4 + 7 + 2);
        let paths: Vec<&str> = res.entries.iter().map(|e| e.archive_path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "keep.txt",
                "nested/",
                "nested/also_keep.bin",
                "regular.tmp",
            ]
        );

        // Single-file temp source should also be excluded.
        let single_tmp = dir.path().join(".archive-helper-single.tmp");
        std::fs::write(&single_tmp, b"ignored")?;
        let single_res = scan_sources(&[single_tmp], true)?;
        assert!(single_res.entries.is_empty());
        assert_eq!(single_res.total_files, 0);
        assert_eq!(single_res.total_bytes, 0);
        Ok(())
    }

    #[test]
    fn test_scan_extension_prediction_accuracy() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;

        // 1. Game folder with config.ini (like Factorio\config\config.ini) or Desktop.ini -> Zip
        let game_dir = dir.path().join("FactorioLike");
        std::fs::create_dir_all(game_dir.join("config"))?;
        std::fs::write(game_dir.join("Desktop.INI"), b"[.ShellClassInfo]")?;
        std::fs::write(game_dir.join("config").join("config.ini"), b"[graphics]\nvsync=true\n")?;
        assert_eq!(
            scan_sources(&[game_dir], true)?.predicted_extension,
            ArchiveExtension::Zip
        );

        // 2. Quaver skin.ini (= syntax + [General]/[4K]) -> Qs; unrelated skin.ini -> Zip
        let quaver_skin = dir.path().join("QuaverSkin");
        std::fs::create_dir(&quaver_skin)?;
        std::fs::write(
            quaver_skin.join("skin.ini"),
            b"[General]\nName = Pl0x: Quaver Port\nAuthor = Someone\n[4K]\nDefaultSkin = Bar\n",
        )?;
        assert_eq!(
            scan_sources(&[quaver_skin], true)?.predicted_extension,
            ArchiveExtension::Qs
        );

        let generic_skin_ini = dir.path().join("GenericSkinIni");
        std::fs::create_dir(&generic_skin_ini)?;
        std::fs::write(
            generic_skin_ini.join("skin.ini"),
            b"[Rainmeter]\nUpdate=1000\nBackgroundMode=2\n",
        )?;
        assert_eq!(
            scan_sources(&[generic_skin_ini], true)?.predicted_extension,
            ArchiveExtension::Zip
        );

        // Quaver mapset (.qua YAML at root) -> Qp; fake .qua -> Zip
        let quaver_map = dir.path().join("QuaverMap");
        std::fs::create_dir(&quaver_map)?;
        std::fs::write(
            quaver_map.join("12.qua"),
            b"AudioFile: audio.mp3\nMode: Keys7\nTimingPoints:\n  - StartTime: 0\n    Bpm: 205\n",
        )?;
        assert_eq!(
            scan_sources(&[quaver_map], true)?.predicted_extension,
            ArchiveExtension::Qp
        );

        let fake_qua = dir.path().join("FakeQua");
        std::fs::create_dir(&fake_qua)?;
        std::fs::write(fake_qua.join("bad.qua"), b"not a quaver map")?;
        assert_eq!(
            scan_sources(&[fake_qua], true)?.predicted_extension,
            ArchiveExtension::Zip
        );

        // 3. Nested skin.ini or nested .osu (parent Skins/Songs folder or extra pack) -> Zip
        let parent_skins = dir.path().join("SkinsParent");
        std::fs::create_dir_all(parent_skins.join("SkinA"))?;
        std::fs::write(
            parent_skins.join("SkinA").join("skin.ini"),
            b"[General]\nName: SkinA\n",
        )?;
        assert_eq!(
            scan_sources(&[parent_skins], true)?.predicted_extension,
            ArchiveExtension::Zip
        );

        let parent_songs = dir.path().join("SongsParent");
        std::fs::create_dir_all(parent_songs.join("MapA"))?;
        std::fs::write(
            parent_songs.join("MapA").join("song.osu"),
            b"osu file format v14\n[General]\nMode: 0\n",
        )?;
        assert_eq!(
            scan_sources(&[parent_songs], true)?.predicted_extension,
            ArchiveExtension::Zip
        );

        // 4. UTF-16 LE BOM osu! skin.ini and headerless/prefixed skin.ini -> Osk
        let utf16_skin = dir.path().join("Utf16Skin");
        std::fs::create_dir(&utf16_skin)?;
        let utf16_text = "[General]\r\nName: Unicode Skin\r\nAuthor: Tester\r\n";
        let mut utf16_bytes = vec![0xFFu8, 0xFEu8];
        for unit in utf16_text.encode_utf16() {
            utf16_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        std::fs::write(utf16_skin.join("SKIN.INI"), &utf16_bytes)?;
        assert_eq!(
            scan_sources(&[utf16_skin], true)?.predicted_extension,
            ArchiveExtension::Osk
        );

        let quirk_skin = dir.path().join("QuirkSkin");
        std::fs::create_dir(&quirk_skin)?;
        std::fs::write(
            quirk_skin.join("skin.ini"),
            b"Name: Headerless Skin\nVersion: 2.7\nCursorExpand: 0\n",
        )?;
        assert_eq!(
            scan_sources(&[quirk_skin], true)?.predicted_extension,
            ArchiveExtension::Osk
        );

        // 5. Minimal asset-only osu! skin without skin.ini -> Osk
        let asset_skin = dir.path().join("MinimalAssetSkin");
        std::fs::create_dir(&asset_skin)?;
        std::fs::write(asset_skin.join("hitcircle.png"), b"png")?;
        std::fs::write(asset_skin.join("approachcircle.png"), b"png")?;
        assert_eq!(
            scan_sources(&[asset_skin], true)?.predicted_extension,
            ArchiveExtension::Osk
        );

        // 6. Fake .osu file without beatmap header -> Zip
        let fake_osu = dir.path().join("FakeOsu");
        std::fs::create_dir(&fake_osu)?;
        std::fs::write(fake_osu.join("notes.osu"), b"not an osu beatmap")?;
        assert_eq!(
            scan_sources(&[fake_osu], true)?.predicted_extension,
            ArchiveExtension::Zip
        );

        // 7. Beatmap with custom bundled skin.ini -> Osz wins over Osk
        let osu_and_ini = dir.path().join("MixedMap");
        std::fs::create_dir(&osu_and_ini)?;
        std::fs::write(osu_and_ini.join("skin.ini"), b"[General]\nName: MapSkin\n")?;
        std::fs::write(
            osu_and_ini.join("Track.OSU"),
            b"osu file format v14\n[General]\nMode: 0\n",
        )?;
        assert_eq!(
            scan_sources(std::slice::from_ref(&osu_and_ini), true)?.predicted_extension,
            ArchiveExtension::Osz
        );

        // 8. predict_ext = false forces Zip
        assert_eq!(
            scan_sources(&[osu_and_ini], false)?.predicted_extension,
            ArchiveExtension::Zip
        );

        // 9. Multi-source files inside one skin folder -> Osk; two separate skin folders -> Zip
        let multi_skin_files = dir.path().join("MultiFilesSkin");
        std::fs::create_dir(&multi_skin_files)?;
        let f_ini = multi_skin_files.join("skin.ini");
        let f_cur = multi_skin_files.join("cursor.png");
        std::fs::write(&f_ini, b"[General]\nName: Multi\n")?;
        std::fs::write(&f_cur, b"png")?;
        assert_eq!(
            scan_sources(&[f_ini, f_cur], true)?.predicted_extension,
            ArchiveExtension::Osk
        );

        let s1 = dir.path().join("Skin1");
        let s2 = dir.path().join("Skin2");
        std::fs::create_dir(&s1)?;
        std::fs::create_dir(&s2)?;
        std::fs::write(s1.join("skin.ini"), b"[General]\nName: S1\n")?;
        std::fs::write(s2.join("skin.ini"), b"[General]\nName: S2\n")?;
        assert_eq!(
            scan_sources(&[s1, s2], true)?.predicted_extension,
            ArchiveExtension::Zip
        );

        Ok(())
    }

    #[test]
    fn test_scan_inside_single_thread_rayon_pool_does_not_deadlock(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let root = dir.path().join("PoolRoot");
        std::fs::create_dir_all(root.join("a/b"))?;
        std::fs::create_dir_all(root.join("c/d"))?;
        std::fs::write(root.join("a/1.txt"), b"1")?;
        std::fs::write(root.join("a/b/2.txt"), b"22")?;
        std::fs::write(root.join("c/d/3.txt"), b"333")?;

        let pool = rayon::ThreadPoolBuilder::new().num_threads(1).build()?;
        let res = pool.install(|| scan_sources(&[root], false))?;
        assert_eq!(res.total_files, 3);
        assert_eq!(res.total_dirs, 4);
        assert_eq!(res.total_bytes, 6);
        Ok(())
    }

    #[test]
    fn test_scan_errors_empty_and_not_found() {
        assert!(matches!(scan_sources(&[], true), Err(ArchiveError::EmptySource)));

        let missing = PathBuf::from("nonexistent_archive_helper_scanner_path_12345");
        assert!(matches!(
            scan_sources(std::slice::from_ref(&missing), true),
            Err(ArchiveError::SourceNotFound(_))
        ));
    }

    #[cfg(windows)]
    #[test]
    fn test_win32_extended_path_normalization_and_filetime() {
        let decode = |p: &str| -> String {
            let w = to_win32_extended_wide(Path::new(p));
            String::from_utf16_lossy(&w)
        };

        assert_eq!(decode(r"C:\"), r"\\?\C:\");
        assert_eq!(decode(r"C:\dir\"), r"\\?\C:\dir");
        assert_eq!(decode(r"C:\dir"), r"\\?\C:\dir");
        assert_eq!(decode(r"\\?\C:\"), r"\\?\C:\");
        assert_eq!(decode(r"\\?\C:\dir\"), r"\\?\C:\dir");
        assert_eq!(decode(r"\\server\share"), r"\\?\UNC\server\share");
        assert_eq!(decode(r"\\server\share\"), r"\\?\UNC\server\share");
        assert_eq!(decode(r"\\?\UNC\server\share\"), r"\\?\UNC\server\share");

        // 1970-01-01T00:00:00Z + 1.5s = (11_644_473_601) * 10_000_000 + 5_000_000 ticks
        let ticks: u64 = 11_644_473_601 * 10_000_000 + 5_000_000;
        let ft = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        let st = filetime_to_system_time(ft).expect("valid FILETIME");
        let dur = st.duration_since(UNIX_EPOCH).expect("post-epoch");
        assert_eq!(dur, Duration::new(1, 500_000_000));
    }
}
