use crate::error::ArchiveError;
use std::fs::{File, OpenOptions};
use std::path::{Component, Path, PathBuf};
use std::thread::sleep;
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;

#[cfg(windows)]
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, ERROR_PATH_NOT_FOUND,
    GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    DeleteFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_SEQUENTIAL_SCAN, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch,
    FindFirstFileExW, FindNextFileW, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
    RemoveDirectoryW, SetFileAttributesW, WIN32_FIND_DATAW,
};

/// Opens a file for reading with permissive sharing (`FILE_SHARE_READ | WRITE | DELETE`)
/// and `FILE_FLAG_SEQUENTIAL_SCAN` on Windows so files open in other apps can still be read.
pub fn open_resilient_read(path: &Path) -> std::io::Result<File> {
    let owned;
    let target = {
        #[cfg(windows)]
        {
            let bytes = path.as_os_str().as_encoded_bytes();
            if (bytes.starts_with(br"\\?\") || bytes.starts_with(br"\\.\"))
                && !bytes.contains(&b'/')
            {
                path
            } else {
                owned = normalize_extended_path(path);
                &owned
            }
        }
        #[cfg(not(windows))]
        {
            owned = normalize_extended_path(path);
            &owned
        }
    };

    let mut options = OpenOptions::new();
    options.read(true);

    #[cfg(windows)]
    {
        let share_mode = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        options.share_mode(share_mode);
        options.custom_flags(FILE_FLAG_SEQUENTIAL_SCAN);
    }

    options.open(target)
}

#[cfg(windows)]
fn apply_extended_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if s.starts_with(r"\\?\") || s.starts_with(r"\\.\") {
        return path;
    }
    if let Some(unc_tail) = s.strip_prefix(r"\\") {
        return PathBuf::from(format!(r"\\?\UNC\{}", unc_tail));
    }
    PathBuf::from(format!(r"\\?\{}", s))
}

/// Normalizes a Windows path to use the Win32 extended-length prefix (`\\?\`),
/// resolving `.` and `..` segments and handling UNC network paths cleanly.
///
/// On non-Windows platforms, this cleans path components without modifying prefixes.
pub fn normalize_extended_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let raw_cow = path.to_string_lossy();
        let replaced_cow;
        let pre = if raw_cow.contains('/') {
            replaced_cow = raw_cow.replace('/', r"\");
            Path::new(&replaced_cow)
        } else {
            path
        };

        let cleaned = clean_path_components(pre);
        let path_str = cleaned.to_string_lossy();

        if path_str.starts_with(r"\\?\") || path_str.starts_with(r"\\.\") {
            return cleaned;
        }

        // UNC network path: \\server\share -> \\?\UNC\server\share
        if let Some(unc_tail) = path_str.strip_prefix(r"\\") {
            return PathBuf::from(format!(r"\\?\UNC\{}", unc_tail));
        }

        if cleaned.is_absolute() {
            return PathBuf::from(format!(r"\\?\{}", path_str));
        }

        if let Ok(canonical) = dunce::canonicalize(&cleaned) {
            return apply_extended_prefix(canonical);
        }

        if let Ok(abs) = std::path::absolute(&cleaned) {
            let ext = apply_extended_prefix(clean_path_components(&abs));
            if ext.exists() {
                return ext;
            }
        }

        cleaned
    }

    #[cfg(not(windows))]
    {
        clean_path_components(path)
    }
}

/// Resolves relative paths (even when not yet created on disk) to an extended-length absolute path.
pub fn normalize_output_path(path: &Path) -> PathBuf {
    let norm = normalize_extended_path(path);
    #[cfg(windows)]
    {
        let s = norm.to_string_lossy();
        if s.starts_with(r"\\?\") || s.starts_with(r"\\.\") {
            return norm;
        }
        if let Ok(abs) = std::path::absolute(&norm) {
            return normalize_extended_path(&abs);
        }
    }
    norm
}

/// Strips the `\\?\` or `\\?\UNC\` extended length prefix for clean display in UI status bars.
pub fn strip_extended_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{}", unc))
    } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

/// Resolves `.` and `..` components purely lexically without accessing the filesystem.
pub fn clean_path_components(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            _ => out.push(comp.as_os_str()),
        }
    }
    out
}

/// Validates whether a proposed archive folder or file name is legal under Windows Win32 rules.
/// Checks reserved device names (CON, PRN, AUX, NUL, COM1-9, LPT1-9, etc.), forbidden characters,
/// and trailing dots or spaces.
pub fn validate_archive_name(name: &str) -> Result<(), ArchiveError> {
    if name.is_empty() || name.trim().is_empty() {
        return Err(ArchiveError::InvalidArchiveName("Name cannot be empty or whitespace".into()));
    }
    if name.len() > 251 {
        return Err(ArchiveError::InvalidArchiveName("Name exceeds maximum allowed length of 251 characters".into()));
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err(ArchiveError::InvalidArchiveName("Name cannot end with a period or space".into()));
    }

    const FORBIDDEN_CHARS: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
    if name.contains(|c: char| FORBIDDEN_CHARS.contains(&c) || (c as u32) < 32) {
        return Err(ArchiveError::InvalidArchiveName("Name contains invalid characters (< > : \" / \\ | ? * or control characters)".into()));
    }

    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = [
        "CON", "PRN", "AUX", "NUL", "CLOCK$", "CONIN$", "CONOUT$",
    ];
    if reserved.contains(&stem.as_str()) {
        return Err(ArchiveError::InvalidArchiveName(format!("'{}' is a reserved Windows device name", stem)));
    }

    if stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) {
        let last_char = stem.chars().nth(3).unwrap();
        if "123456789¹²³".contains(last_char) {
            return Err(ArchiveError::InvalidArchiveName(format!("'{}' is a reserved Windows port name", stem)));
        }
    }

    Ok(())
}

/// Checks whether `child` is equal to or located inside `directory`.
pub fn is_same_or_child_path(child: &Path, directory: &Path) -> bool {
    let child_clean = clean_path_components(child);
    let dir_clean = clean_path_components(directory);

    if child_clean == dir_clean {
        return true;
    }

    if let Ok(rel) = child_clean.strip_prefix(&dir_clean) {
        !rel.as_os_str().is_empty()
    } else {
        false
    }
}

/// Filters out redundant descendant paths if their ancestor is already included in the list.
/// Also removes duplicate paths.
pub fn filter_redundant_sources(sources: &[PathBuf]) -> Vec<PathBuf> {
    if sources.len() <= 1 {
        return sources.iter().map(|p| clean_path_components(p)).collect();
    }

    let mut cleaned: Vec<PathBuf> = sources
        .iter()
        .map(|p| clean_path_components(p))
        .collect();

    cleaned.sort();
    cleaned.dedup();

    let mut filtered: Vec<PathBuf> = Vec::with_capacity(cleaned.len());
    let mut active_ancestor: Option<PathBuf> = None;

    for path in cleaned {
        let norm_path = normalize_extended_path(&path);
        if let Some(ref anc) = active_ancestor {
            if norm_path != *anc && is_same_or_child_path(&norm_path, anc) {
                continue;
            }
            active_ancestor = None;
        }
        if norm_path.is_dir() {
            active_ancestor = Some(norm_path);
        }
        filtered.push(path);
    }
    filtered
}

/// Resilient file deletion that clears read-only attributes and retries on transient locks.
pub fn safe_delete_file(path: &Path, max_retries: u32, delay: Duration) -> std::io::Result<()> {
    if max_retries == 0 {
        return Ok(());
    }
    let norm = normalize_extended_path(path);

    #[cfg(windows)]
    {
        let path_wide = to_wide_null(&norm);
        for attempt in 1..=max_retries {
            match delete_file_win32(&path_wide, 0) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) if attempt < max_retries => {
                    tracing::debug!(
                        "Retry {}/{} deleting file '{}': {}",
                        attempt,
                        max_retries,
                        path.display(),
                        e
                    );
                    sleep(delay);
                }
                Err(e) => return Err(e),
            }
        }
        return Ok(());
    }

    #[cfg(not(windows))]
    {
    if !norm.exists() {
        return Ok(());
    }

    for attempt in 1..=max_retries {
        if let Ok(meta) = std::fs::metadata(&norm) {
            let mut perm = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            if perm.readonly() {
                perm.set_readonly(false);
                let _ = std::fs::set_permissions(&norm, perm);
            }
        }

        match std::fs::remove_file(&norm) {
            Ok(_) => return Ok(()),
            Err(e) if attempt < max_retries => {
                tracing::debug!("Retry {}/{} deleting file '{}': {}", attempt, max_retries, path.display(), e);
                sleep(delay);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
    }
}

#[cfg(windows)]
fn join_wide_child_into(out: &mut Vec<u16>, dir_wide: &[u16], child_name: &[u16]) {
    let base_len = dir_wide.len().saturating_sub(1);
    let needs_sep = base_len > 0 && dir_wide[base_len - 1] != b'\\' as u16;
    out.clear();
    out.reserve(base_len + usize::from(needs_sep) + child_name.len() + 1);
    out.extend_from_slice(&dir_wide[..base_len]);
    if needs_sep {
        out.push(b'\\' as u16);
    }
    out.extend_from_slice(child_name);
    out.push(0);
}

#[cfg(not(windows))]
fn clear_readonly_streaming(dir: &Path) {
    for entry in walkdir::WalkDir::new(dir).into_iter().flatten() {
        if let Ok(meta) = entry.metadata() {
            let mut perm = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            if perm.readonly() {
                perm.set_readonly(false);
                let _ = std::fs::set_permissions(entry.path(), perm);
            }
        }
    }
}

#[cfg(windows)]
struct FindHandleGuard(HANDLE);

#[cfg(windows)]
impl Drop for FindHandleGuard {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE && !self.0.is_null() {
            unsafe { FindClose(self.0) };
        }
    }
}

#[cfg(windows)]
#[inline]
fn is_not_found_win32(err: u32) -> bool {
    err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND
}

#[cfg(windows)]
fn to_wide_null(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn join_wide_child(dir_wide_with_nul: &[u16], child_name: &[u16]) -> Vec<u16> {
    let base_len = dir_wide_with_nul.len().saturating_sub(1);
    let base = &dir_wide_with_nul[..base_len];
    let needs_sep = base.last().copied() != Some(b'\\' as u16);
    let mut out = Vec::with_capacity(base_len + usize::from(needs_sep) + child_name.len() + 1);
    out.extend_from_slice(base);
    if needs_sep {
        out.push(b'\\' as u16);
    }
    out.extend_from_slice(child_name);
    out.push(0);
    out
}

#[cfg(windows)]
fn delete_file_win32(path_wide: &[u16], attrs: u32) -> std::io::Result<()> {
    if (attrs & FILE_ATTRIBUTE_READONLY) != 0 {
        unsafe { SetFileAttributesW(path_wide.as_ptr(), attrs & !FILE_ATTRIBUTE_READONLY) };
    }

    if unsafe { DeleteFileW(path_wide.as_ptr()) } != 0 {
        return Ok(());
    }

    let mut err = unsafe { GetLastError() };
    if is_not_found_win32(err) {
        return Ok(());
    }

    if err == ERROR_ACCESS_DENIED && (attrs & FILE_ATTRIBUTE_READONLY) == 0 {
        let cur = unsafe { GetFileAttributesW(path_wide.as_ptr()) };
        if cur != INVALID_FILE_ATTRIBUTES && (cur & FILE_ATTRIBUTE_READONLY) != 0 {
            unsafe { SetFileAttributesW(path_wide.as_ptr(), cur & !FILE_ATTRIBUTE_READONLY) };
            if unsafe { DeleteFileW(path_wide.as_ptr()) } != 0 {
                return Ok(());
            }
            err = unsafe { GetLastError() };
            if is_not_found_win32(err) {
                return Ok(());
            }
        }
    }

    Err(std::io::Error::from_raw_os_error(err as i32))
}

#[cfg(windows)]
fn remove_dir_win32(path_wide: &[u16], attrs: u32) -> std::io::Result<()> {
    if (attrs & FILE_ATTRIBUTE_READONLY) != 0 {
        unsafe { SetFileAttributesW(path_wide.as_ptr(), attrs & !FILE_ATTRIBUTE_READONLY) };
    }

    if unsafe { RemoveDirectoryW(path_wide.as_ptr()) } != 0 {
        return Ok(());
    }

    let mut err = unsafe { GetLastError() };
    if is_not_found_win32(err) {
        return Ok(());
    }

    if err == ERROR_ACCESS_DENIED {
        let cur = unsafe { GetFileAttributesW(path_wide.as_ptr()) };
        if cur != INVALID_FILE_ATTRIBUTES && (cur & FILE_ATTRIBUTE_READONLY) != 0 {
            unsafe { SetFileAttributesW(path_wide.as_ptr(), cur & !FILE_ATTRIBUTE_READONLY) };
            if unsafe { RemoveDirectoryW(path_wide.as_ptr()) } != 0 {
                return Ok(());
            }
            err = unsafe { GetLastError() };
            if is_not_found_win32(err) {
                return Ok(());
            }
        }
    }

    Err(std::io::Error::from_raw_os_error(err as i32))
}

#[cfg(windows)]
fn delete_dir_recursive_win32(dir_wide: Vec<u16>, dir_attrs: u32) -> std::io::Result<()> {
    // Never traverse into directory symlinks or NTFS junctions; unlink the reparse point itself.
    if (dir_attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return remove_dir_win32(&dir_wide, dir_attrs);
    }

    let pattern = join_wide_child(&dir_wide, &[b'*' as u16]);
    let mut subdirs: Vec<(Vec<u16>, u32)> = Vec::new();
    let mut pending_files: Vec<(Vec<u16>, u32)> = Vec::new();
    let mut file_wide_scratch: Vec<u16> = Vec::with_capacity(dir_wide.len() + 64);
    let mut first_err: Option<std::io::Error> = None;

    {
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
            let err = unsafe { GetLastError() };
            if err == ERROR_PATH_NOT_FOUND {
                return Ok(());
            }
            if err == ERROR_FILE_NOT_FOUND {
                return remove_dir_win32(&dir_wide, dir_attrs);
            }
            return Err(std::io::Error::from_raw_os_error(err as i32));
        }

        let _guard = FindHandleGuard(handle);

        loop {
            let name_len = find_data
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(find_data.cFileName.len());
            let name = &find_data.cFileName[..name_len];

            let is_dot = name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16];
            if !is_dot {
                let attrs = find_data.dwFileAttributes;
                if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                    let child_wide = join_wide_child(&dir_wide, name);
                    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                        if let Err(e) = remove_dir_win32(&child_wide, attrs) {
                            first_err.get_or_insert(e);
                        }
                    } else {
                        subdirs.push((child_wide, attrs));
                    }
                } else {
                    const PARALLEL_FILE_UNLINK_THRESHOLD: usize = 64;
                    if subdirs.is_empty() || pending_files.len() >= PARALLEL_FILE_UNLINK_THRESHOLD {
                        pending_files.push((join_wide_child(&dir_wide, name), attrs));
                    } else {
                        join_wide_child_into(&mut file_wide_scratch, &dir_wide, name);
                        if let Err(e) = delete_file_win32(&file_wide_scratch, attrs) {
                            first_err.get_or_insert(e);
                        }
                    }
                }
            }

            if unsafe { FindNextFileW(handle, (&raw mut find_data).cast()) } == 0 {
                let err = unsafe { GetLastError() };
                if err != ERROR_NO_MORE_FILES {
                    first_err.get_or_insert_with(|| std::io::Error::from_raw_os_error(err as i32));
                }
                break;
            }
        }
    }

    if !pending_files.is_empty() {
        if pending_files.len() >= 128 {
            use rayon::prelude::*;
            let file_err: std::sync::Mutex<Option<std::io::Error>> = std::sync::Mutex::new(None);
            pending_files.par_chunks(32).for_each(|chunk| {
                for (path_wide, attrs) in chunk {
                    if let Err(e) = delete_file_win32(path_wide, *attrs) {
                        let mut guard = file_err.lock().unwrap_or_else(|p| p.into_inner());
                        if guard.is_none() {
                            *guard = Some(e);
                        }
                    }
                }
            });
            if let Some(e) = file_err.into_inner().unwrap_or_else(|p| p.into_inner()) {
                first_err.get_or_insert(e);
            }
        } else {
            for (path_wide, attrs) in pending_files {
                if let Err(e) = delete_file_win32(&path_wide, attrs) {
                    first_err.get_or_insert(e);
                }
            }
        }
    }

    if subdirs.len() == 1 {
        let (sub_wide, sub_attrs) = subdirs.pop().unwrap();
        if let Err(e) = delete_dir_recursive_win32(sub_wide, sub_attrs) {
            first_err.get_or_insert(e);
        }
    } else if subdirs.len() > 1 {
        let sub_err: std::sync::Mutex<Option<std::io::Error>> = std::sync::Mutex::new(None);
        rayon::in_place_scope(|scope| {
            let mut iter = subdirs.into_iter();
            let first = iter.next();
            for (sub_wide, sub_attrs) in iter {
                let sub_err_ref = &sub_err;
                scope.spawn(move |_| {
                    if let Err(e) = delete_dir_recursive_win32(sub_wide, sub_attrs) {
                        let mut guard = sub_err_ref.lock().unwrap_or_else(|p| p.into_inner());
                        if guard.is_none() {
                            *guard = Some(e);
                        }
                    }
                });
            }
            if let Some((sub_wide, sub_attrs)) = first
                && let Err(e) = delete_dir_recursive_win32(sub_wide, sub_attrs)
            {
                let mut guard = sub_err.lock().unwrap_or_else(|p| p.into_inner());
                if guard.is_none() {
                    *guard = Some(e);
                }
            }
        });
        if let Some(e) = sub_err.into_inner().unwrap_or_else(|p| p.into_inner()) {
            first_err.get_or_insert(e);
        }
    }

    if let Some(e) = first_err {
        return Err(e);
    }

    remove_dir_win32(&dir_wide, dir_attrs)
}

#[cfg(windows)]
fn delete_dir_parallel_win32(norm: &Path) -> std::io::Result<()> {
    let dir_wide = to_wide_null(norm);
    let attrs = unsafe { GetFileAttributesW(dir_wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        let err = unsafe { GetLastError() };
        if is_not_found_win32(err) {
            return Ok(());
        }
        return Err(std::io::Error::from_raw_os_error(err as i32));
    }
    delete_dir_recursive_win32(dir_wide, attrs)
}

/// Resilient recursive directory deletion that clears read-only attributes on all nested files.
///
/// On Windows, enumerates and unlinks files/subdirectories in parallel across subdirectories
/// while avoiding traversal into reparse points (symlinks/junctions) and clearing `READONLY`
/// attributes inline before unlinking.
pub fn safe_delete_dir_all(path: &Path, max_retries: u32, delay: Duration) -> std::io::Result<()> {
    if max_retries == 0 {
        return Ok(());
    }
    let norm = normalize_extended_path(path);

    #[cfg(windows)]
    {
        for attempt in 1..=max_retries {
            match delete_dir_parallel_win32(&norm) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) if attempt < max_retries => {
                    tracing::debug!(
                        "Retry {}/{} deleting directory '{}': {}",
                        attempt,
                        max_retries,
                        path.display(),
                        e
                    );
                    sleep(delay);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        for attempt in 1..=max_retries {
            if attempt > 1 {
                clear_readonly_streaming(&norm);
            }

            match std::fs::remove_dir_all(&norm) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) if attempt < max_retries => {
                    tracing::debug!(
                        "Retry {}/{} deleting directory '{}': {}",
                        attempt,
                        max_retries,
                        path.display(),
                        e
                    );
                    sleep(delay);
                }
                Err(e) if max_retries == 1 && e.kind() == std::io::ErrorKind::PermissionDenied => {
                    clear_readonly_streaming(&norm);
                    return match std::fs::remove_dir_all(&norm) {
                        Ok(()) => Ok(()),
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(err) => Err(err),
                    };
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_archive_names() {
        assert!(validate_archive_name("MyBeatmap").is_ok());
        assert!(validate_archive_name("Skin_v2.1 (Final)").is_ok());
        assert!(validate_archive_name("CON").is_err());
        assert!(validate_archive_name("COM1").is_err());
        assert!(validate_archive_name("AUX.zip").is_err());
        assert!(validate_archive_name("bad:name").is_err());
        assert!(validate_archive_name("ends_with_dot.").is_err());
        assert!(validate_archive_name("ends_with_space ").is_err());
    }

    #[test]
    fn test_path_hierarchy() {
        let parent = Path::new("C:/Games/osu/Songs");
        let child = Path::new("C:/Games/osu/Songs/12345 Map");
        let outside = Path::new("C:/Games/osu/Skins");

        assert!(is_same_or_child_path(child, parent));
        assert!(is_same_or_child_path(parent, parent));
        assert!(!is_same_or_child_path(outside, parent));
    }

    #[test]
    fn test_safe_delete_dir_all_fast_path_and_missing() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("normal_tree");
        let nested = target.join("sub");
        std::fs::create_dir_all(&nested)?;
        std::fs::write(target.join("a.txt"), b"hello")?;
        std::fs::write(nested.join("b.txt"), b"world")?;

        safe_delete_dir_all(&target, 3, Duration::from_millis(5))?;
        assert!(!target.exists());

        // Missing path should succeed cleanly.
        let missing = dir.path().join("does_not_exist");
        safe_delete_dir_all(&missing, 3, Duration::from_millis(5))?;
        Ok(())
    }

    #[test]
    fn test_safe_delete_dir_all_readonly_files() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("readonly_tree");
        let nested = target.join("nested");
        std::fs::create_dir_all(&nested)?;

        let ro_file = nested.join("locked_ro.txt");
        std::fs::write(&ro_file, b"readonly payload")?;
        let mut perms = std::fs::metadata(&ro_file)?.permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&ro_file, perms)?;

        safe_delete_dir_all(&target, 3, Duration::from_millis(5))?;
        assert!(!target.exists());
        Ok(())
    }

    #[test]
    fn test_safe_delete_dir_all_parallel_branches_and_readonly_single_attempt()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("parallel_tree");
        for branch in 0..8 {
            let sub = target.join(format!("branch_{}", branch)).join("leaf");
            std::fs::create_dir_all(&sub)?;
            for idx in 0..10 {
                let p = sub.join(format!("file_{}.txt", idx));
                std::fs::write(&p, b"data")?;
                if idx % 2 == 0 {
                    let mut perms = std::fs::metadata(&p)?.permissions();
                    perms.set_readonly(true);
                    std::fs::set_permissions(&p, perms)?;
                }
            }
        }

        // Should clear READONLY inline and succeed on the very first attempt (max_retries = 1).
        safe_delete_dir_all(&target, 1, Duration::from_millis(0))?;
        assert!(!target.exists());
        Ok(())
    }

    #[test]
    fn test_safe_delete_dir_all_inside_single_thread_rayon_pool()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("rayon_tree");
        for i in 0..4 {
            let sub = target.join(format!("d{}", i));
            std::fs::create_dir_all(&sub)?;
            std::fs::write(sub.join("f.txt"), b"x")?;
        }

        let pool = rayon::ThreadPoolBuilder::new().num_threads(1).build()?;
        pool.install(|| safe_delete_dir_all(&target, 1, Duration::from_millis(0)))?;
        assert!(!target.exists());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn test_safe_delete_dir_all_does_not_traverse_junction() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let external_target = dir.path().join("external_target");
        std::fs::create_dir_all(&external_target)?;
        let survivor = external_target.join("keep_me.txt");
        std::fs::write(&survivor, b"important")?;

        let tree = dir.path().join("tree_with_junction");
        std::fs::create_dir_all(&tree)?;
        std::fs::write(tree.join("regular.txt"), b"bye")?;
        let junction = tree.join("link_to_external");

        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction.to_string_lossy(),
                &external_target.to_string_lossy(),
            ])
            .output()?;
        assert!(
            status.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&status.stderr)
        );

        safe_delete_dir_all(&tree, 1, Duration::from_millis(0))?;
        assert!(!tree.exists());
        assert!(external_target.exists());
        assert!(survivor.exists());
        Ok(())
    }

    #[test]
    fn test_normalize_extended_path_unc_and_relative() -> Result<(), Box<dyn std::error::Error>> {
        #[cfg(windows)]
        {
            assert_eq!(
                normalize_extended_path(Path::new(r"\\server\share\dir\file.txt")),
                PathBuf::from(r"\\?\UNC\server\share\dir\file.txt")
            );
            assert_eq!(
                normalize_extended_path(Path::new(r"\\server\share\dir\..\file.txt")),
                PathBuf::from(r"\\?\UNC\server\share\file.txt")
            );
            assert_eq!(
                apply_extended_prefix(PathBuf::from(r"\\server\share\file.txt")),
                PathBuf::from(r"\\?\UNC\server\share\file.txt")
            );
            assert_eq!(
                normalize_extended_path(Path::new(r"C:\Games\osu\..\Songs")),
                PathBuf::from(r"\\?\C:\Games\Songs")
            );
        }

        let non_existent_rel = Path::new("non_existent_dir/../still_rel.txt");
        let norm_rel = normalize_extended_path(non_existent_rel);
        assert_eq!(norm_rel, PathBuf::from("still_rel.txt"));

        // Existing relative path via open_resilient_read fast-path check
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("sample.txt");
        std::fs::write(&file, b"abc")?;
        let ext = normalize_extended_path(&file);
        let mut f = open_resilient_read(&ext)?;
        let mut buf = String::new();
        std::io::Read::read_to_string(&mut f, &mut buf)?;
        assert_eq!(buf, "abc");

        Ok(())
    }
}
