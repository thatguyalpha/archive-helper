use std::fs;
use std::path::{Path, PathBuf};

use crate::settings::AppSettings;

pub const MAX_SAVED_PASSWORDS: usize = 100;

fn passwords_path() -> Option<PathBuf> {
    Some(AppSettings::app_dir()?.join("passwords.json"))
}

pub fn load() -> Vec<String> {
    match passwords_path() {
        Some(path) => load_from_path(&path),
        None => Vec::new(),
    }
}

pub fn save_password(password: &str) {
    if password.is_empty() {
        return;
    }
    let Some(path) = passwords_path() else {
        return;
    };
    let mut list = load_from_path(&path);
    if record_in_list(&mut list, password, MAX_SAVED_PASSWORDS) {
        save_to_path(&path, &list);
    }
}

pub fn promote_if_present(password: &str) {
    if password.is_empty() {
        return;
    }
    let Some(path) = passwords_path() else {
        return;
    };
    let mut list = load_from_path(&path);
    if let Some(pos) = list.iter().position(|p| p == password) {
        if pos > 0 {
            let entry = list.remove(pos);
            list.insert(0, entry);
            save_to_path(&path, &list);
        }
    }
}

fn load_from_path(path: &Path) -> Vec<String> {
    let Ok(data) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(mut list) = serde_json::from_str::<Vec<String>>(&data) else {
        return Vec::new();
    };
    list.retain(|p| !p.is_empty());
    list.truncate(MAX_SAVED_PASSWORDS);
    list
}

fn save_to_path(path: &Path, list: &[String]) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(list) {
        let _ = fs::write(path, json);
    }
}

fn record_in_list(list: &mut Vec<String>, password: &str, max_len: usize) -> bool {
    if password.is_empty() || max_len == 0 {
        return false;
    }
    if list.first().map(String::as_str) == Some(password) && list.len() <= max_len {
        return false;
    }
    list.retain(|p| p != password);
    list.insert(0, password.to_string());
    list.truncate(max_len);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_record_in_list_dedups_mru_and_caps() {
        let mut list = Vec::new();
        assert!(!record_in_list(&mut list, "", 3));
        assert!(record_in_list(&mut list, "one", 3));
        assert!(!record_in_list(&mut list, "one", 3));
        assert!(record_in_list(&mut list, "two", 3));
        assert!(record_in_list(&mut list, "three", 3));
        assert_eq!(list, vec!["three", "two", "one"]);

        // Re-saving an existing entry moves it to front without duplicating.
        assert!(record_in_list(&mut list, "one", 3));
        assert_eq!(list, vec!["one", "three", "two"]);

        // Adding beyond max_len evicts the oldest entry.
        assert!(record_in_list(&mut list, "four", 3));
        assert_eq!(list, vec!["four", "one", "three"]);
    }

    #[test]
    fn test_load_save_roundtrip_and_invalid_json() {
        let dir = std::env::temp_dir().join(format!("ah_pw_test_{}", std::process::id()));
        let path = dir.join("passwords.json");
        let _ = fs::remove_dir_all(&dir);

        assert!(load_from_path(&path).is_empty());

        save_to_path(&path, &["alpha".to_string(), "".to_string(), "beta".to_string()]);
        assert_eq!(load_from_path(&path), vec!["alpha", "beta"]);

        fs::write(&path, "{not json").unwrap();
        assert!(load_from_path(&path).is_empty());

        let _ = fs::remove_file(&path);
        let _ = fs::remove_dir(&dir);
    }
}
