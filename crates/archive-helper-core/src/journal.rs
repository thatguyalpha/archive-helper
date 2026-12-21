use crate::fs::{normalize_extended_path, safe_delete_file};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

type JournalCache = HashMap<PathBuf, Vec<(PathBuf, PathBuf)>>;
static JOURNAL_CACHE: Mutex<Option<JournalCache>> = Mutex::new(None);

/// Returns whether a given path conforms to the ArchiveHelper temporary file pattern:
/// `.archive-helper-<id>.tmp`.
pub fn is_archive_helper_temp_file(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    file_name.starts_with(".archive-helper-") && file_name.ends_with(".tmp")
}

/// Resolves the default system path to the active temporary files journal.
pub fn get_journal_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(app_data) = std::env::var("APPDATA") {
            return PathBuf::from(app_data)
                .join("ArchiveHelper")
                .join("active_tmp_files.json");
        }
    }

    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".archive-helper")
            .join("active_tmp_files.json");
    }

    std::env::temp_dir().join("archive_helper_active_tmp.json")
}

fn load_journal_entries(journal_path: &Path) -> Vec<PathBuf> {
    if !journal_path.exists() {
        return Vec::new();
    }
    match fs::read_to_string(journal_path) {
        Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

fn write_journal_atomic(journal_path: &Path, json: &str) {
    if let Some(parent) = journal_path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }

    let tmp_name = format!(
        "{}.{}.tmp",
        journal_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("active_tmp_files.json"),
        fastrand::u64(..)
    );
    let tmp_path = match journal_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    };

    if fs::write(&tmp_path, json).is_ok() {
        if fs::rename(&tmp_path, journal_path).is_err() {
            let _ = fs::remove_file(&tmp_path);
            let _ = fs::write(journal_path, json);
        }
    } else {
        let _ = fs::remove_file(&tmp_path);
    }
}

fn save_journal_entries(journal_path: &Path, entries: &[PathBuf]) {
    if entries.is_empty() {
        let _ = fs::remove_file(journal_path);
        return;
    }

    if let Ok(json) = serde_json::to_string(entries) {
        write_journal_atomic(journal_path, &json);
    }
}

fn save_cached_entries(journal_path: &Path, entries: &[(PathBuf, PathBuf)]) {
    if entries.is_empty() {
        let _ = fs::remove_file(journal_path);
        return;
    }

    let raw: Vec<&PathBuf> = entries.iter().map(|(raw, _)| raw).collect();
    if let Ok(json) = serde_json::to_string(&raw) {
        write_journal_atomic(journal_path, &json);
    }
}

fn normalize_for_comparison(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let bytes = path.as_os_str().as_encoded_bytes();
        if bytes.starts_with(br"\\?\") {
            let has_dot = path
                .components()
                .any(|c| matches!(c, std::path::Component::CurDir | std::path::Component::ParentDir));
            if !has_dot {
                return crate::fs::strip_extended_prefix(path);
            }
        }
    }
    if let Ok(canon) = dunce::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let canon_parent = if parent.as_os_str().is_empty() {
            dunce::canonicalize(Path::new("."))
        } else {
            dunce::canonicalize(parent)
        };
        if let Ok(canon_parent) = canon_parent {
            return canon_parent.join(name);
        }
    }
    crate::fs::clean_path_components(path)
}

fn ensure_cached<'a>(
    cache: &'a mut JournalCache,
    journal_path: &Path,
) -> &'a mut Vec<(PathBuf, PathBuf)> {
    if !cache.contains_key(journal_path) {
        let loaded = load_journal_entries(journal_path)
            .into_iter()
            .map(|raw| {
                let norm = normalize_for_comparison(&raw);
                (raw, norm)
            })
            .collect();
        cache.insert(journal_path.to_path_buf(), loaded);
    }
    cache
        .get_mut(journal_path)
        .expect("journal_path was just inserted")
}

/// Registers an active temporary file with the journal at a custom path.
pub fn register_temp_file_at(journal_path: &Path, path: &Path) {
    let mut guard = JOURNAL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = guard.get_or_insert_with(HashMap::new);
    let entries = ensure_cached(cache, journal_path);

    let target_norm = normalize_for_comparison(path);
    if !entries.iter().any(|(_, norm)| *norm == target_norm) {
        entries.push((path.to_path_buf(), target_norm));
        save_cached_entries(journal_path, entries);
    }
}

/// Registers an active temporary file with the default persistent journal.
/// Called immediately when an atomic temporary file is created.
pub fn register_temp_file(path: &Path) {
    register_temp_file_at(&get_journal_path(), path);
}

/// Unregisters an active temporary file from the journal at a custom path.
pub fn unregister_temp_file_at(journal_path: &Path, path: &Path) {
    let mut guard = JOURNAL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = guard.get_or_insert_with(HashMap::new);
    let entries = ensure_cached(cache, journal_path);

    let target_norm = normalize_for_comparison(path);
    let original_len = entries.len();
    entries.retain(|(_, norm)| *norm != target_norm);

    if entries.len() != original_len {
        save_cached_entries(journal_path, entries);
    }
}

/// Unregisters an active temporary file from the default journal.
/// Called upon atomic commit or clean abort/destruction.
pub fn unregister_temp_file(path: &Path) {
    unregister_temp_file_at(&get_journal_path(), path);
}

/// Sweeps the journal at the specified path and deletes all orphaned temporary files.
pub fn cleanup_orphaned_temp_files_at(journal_path: &Path) -> Vec<PathBuf> {
    let mut guard = JOURNAL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = guard.get_or_insert_with(HashMap::new);

    let entries = load_journal_entries(journal_path);
    if entries.is_empty() {
        cache.remove(journal_path);
        return Vec::new();
    }

    let mut remaining = Vec::new();
    let mut cleaned = Vec::new();

    for path in entries {
        if !is_archive_helper_temp_file(&path) {
            tracing::warn!(
                "Ignoring untrusted journal entry '{}' (does not match .archive-helper-*.tmp)",
                path.display()
            );
            continue;
        }

        let norm = normalize_extended_path(&path);
        if !norm.exists() {
            continue;
        }

        match safe_delete_file(&path, 3, Duration::from_millis(100)) {
            Ok(_) => {
                tracing::info!("Cleaned up orphaned temporary file: {}", path.display());
                cleaned.push(path);
            }
            Err(e) => {
                tracing::warn!(
                    "Could not remove orphaned temporary file '{}' (may still be locked by another process): {}",
                    path.display(),
                    e
                );
                // Keep locked files in the journal so they can be cleaned on subsequent runs
                remaining.push(path);
            }
        }
    }

    save_journal_entries(journal_path, &remaining);
    if remaining.is_empty() {
        cache.remove(journal_path);
    } else {
        let cached_remaining = remaining
            .into_iter()
            .map(|raw| {
                let norm = normalize_for_comparison(&raw);
                (raw, norm)
            })
            .collect();
        cache.insert(journal_path.to_path_buf(), cached_remaining);
    }
    cleaned
}

/// Sweeps the default persistent journal and deletes all orphaned temporary files that remain
/// from previous crashed, interrupted, or forcibly terminated sessions.
///
/// Returns the list of successfully cleaned temporary file paths.
pub fn cleanup_orphaned_temp_files() -> Vec<PathBuf> {
    cleanup_orphaned_temp_files_at(&get_journal_path())
}

/// Scans a directory for any un-journaled `.archive-helper-*.tmp` files and safely removes them.
/// Useful for sweeping directories containing leftover files from older sessions.
pub fn cleanup_temp_files_in_dir(dir: &Path) -> Vec<PathBuf> {
    let mut cleaned = Vec::new();
    let read_dir = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(_) => return cleaned,
    };

    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.is_file()
            && is_archive_helper_temp_file(&path)
            && safe_delete_file(&path, 2, Duration::from_millis(50)).is_ok()
        {
            cleaned.push(path);
        }
    }

    cleaned
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_is_archive_helper_temp_file() {
        assert!(is_archive_helper_temp_file(Path::new(
            ".archive-helper-123456789.tmp"
        )));
        assert!(is_archive_helper_temp_file(Path::new(
            "C:/games/.archive-helper-999.tmp"
        )));
        assert!(is_archive_helper_temp_file(Path::new(
            r"\\?\D:\folder\.archive-helper-42.tmp"
        )));

        assert!(!is_archive_helper_temp_file(Path::new("normal_file.tmp")));
        assert!(!is_archive_helper_temp_file(Path::new(
            ".archive-helper-123.zip"
        )));
        assert!(!is_archive_helper_temp_file(Path::new("important_doc.pdf")));
    }

    #[test]
    fn test_journal_registration_lifecycle() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let journal_file = dir.path().join("active_tmp_files.json");

        let fake_temp1 = dir.path().join(".archive-helper-111.tmp");
        let fake_temp2 = dir.path().join(".archive-helper-222.tmp");
        fs::write(&fake_temp1, b"temp data 1")?;
        fs::write(&fake_temp2, b"temp data 2")?;

        register_temp_file_at(&journal_file, &fake_temp1);
        register_temp_file_at(&journal_file, &fake_temp2);

        let entries = load_journal_entries(&journal_file);
        assert_eq!(entries.len(), 2);

        unregister_temp_file_at(&journal_file, &fake_temp1);
        let entries = load_journal_entries(&journal_file);
        assert_eq!(entries.len(), 1);

        let cleaned = cleanup_orphaned_temp_files_at(&journal_file);
        assert_eq!(cleaned.len(), 1);
        assert!(
            !fake_temp2.exists(),
            "Orphaned temp file 2 must have been deleted"
        );

        let entries = load_journal_entries(&journal_file);
        assert!(entries.is_empty());

        Ok(())
    }

    #[test]
    fn test_cleanup_security_ignores_non_temp_files() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let journal_file = dir.path().join("active_tmp_files.json");

        let important_file = dir.path().join("user_document.txt");
        fs::write(&important_file, b"cannot be deleted")?;

        save_journal_entries(&journal_file, std::slice::from_ref(&important_file));

        let cleaned = cleanup_orphaned_temp_files_at(&journal_file);
        assert!(cleaned.is_empty());
        assert!(
            important_file.exists(),
            "Non-matching file must never be deleted"
        );

        Ok(())
    }

    #[test]
    fn test_cleanup_temp_files_in_dir() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let temp1 = dir.path().join(".archive-helper-555.tmp");
        let temp2 = dir.path().join(".archive-helper-666.tmp");
        let regular = dir.path().join("keep_me.txt");

        fs::write(&temp1, b"abandoned 1")?;
        fs::write(&temp2, b"abandoned 2")?;
        fs::write(&regular, b"real data")?;

        let cleaned = cleanup_temp_files_in_dir(dir.path());
        assert_eq!(cleaned.len(), 2);
        assert!(!temp1.exists());
        assert!(!temp2.exists());
        assert!(regular.exists(), "Regular file must remain untouched");

        Ok(())
    }

    #[test]
    fn test_journal_concurrent_register_unregister_and_cache_coherence(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let journal_file = dir.path().join("concurrent_tmp_files.json");

        let mut handles = Vec::new();
        for t in 0..4 {
            let j_path = journal_file.clone();
            let base = dir.path().to_path_buf();
            handles.push(std::thread::spawn(move || {
                for i in 0..15 {
                    let f = base.join(format!(".archive-helper-{}-{}.tmp", t, i));
                    fs::write(&f, b"x").unwrap();
                    register_temp_file_at(&j_path, &f);
                    if i % 2 == 0 {
                        unregister_temp_file_at(&j_path, &f);
                        let _ = fs::remove_file(&f);
                    }
                }
            }));
        }

        for h in handles {
            h.join().unwrap();
        }

        let on_disk = load_journal_entries(&journal_file);
        assert_eq!(on_disk.len(), 4 * 7);

        // Verify compact JSON (no pretty-print newlines)
        let raw_json = fs::read_to_string(&journal_file)?;
        assert!(!raw_json.contains('\n'));

        // Write a different entry directly to disk while cache is warm, then verify cleanup reads fresh from disk.
        let direct_orphan = dir.path().join(".archive-helper-direct-orphan.tmp");
        fs::write(&direct_orphan, b"orphan")?;
        save_journal_entries(&journal_file, std::slice::from_ref(&direct_orphan));

        let cleaned = cleanup_orphaned_temp_files_at(&journal_file);
        assert_eq!(cleaned.len(), 1);
        assert!(!direct_orphan.exists());
        assert!(!journal_file.exists());

        // Cache should be synchronized/invalidated so subsequent register starts from empty state.
        let fresh_tmp = dir.path().join(".archive-helper-fresh.tmp");
        fs::write(&fresh_tmp, b"fresh")?;
        register_temp_file_at(&journal_file, &fresh_tmp);
        assert_eq!(load_journal_entries(&journal_file).len(), 1);

        // Duplicate registration with uncleaned `.` segment should deduplicate cleanly.
        let dot_alias = dir.path().join(".").join(".archive-helper-fresh.tmp");
        register_temp_file_at(&journal_file, &dot_alias);
        assert_eq!(load_journal_entries(&journal_file).len(), 1);

        unregister_temp_file_at(&journal_file, &fresh_tmp);
        assert!(!journal_file.exists());

        Ok(())
    }
}
