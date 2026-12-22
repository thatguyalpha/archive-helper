use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CustomManagerEntry {
    pub name: String,
    pub exe_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AppSettings {
    pub delete_zip: bool,
    pub fast_zip: bool,
    pub predict_ext: bool,
    pub keep_mtime_zip: bool,
    pub single_folder_zip: bool,
    pub delete_unzip: bool,
    pub fast_unzip: bool,
    pub keep_top_dir: bool,
    pub keep_mtime_unzip: bool,
    pub always_on_top: bool,
    #[serde(default)]
    pub start_as_admin: bool,
    pub use_binary_units: bool,

    // Separate settings for the Quick-Open popup window
    #[serde(default = "default_true")]
    pub quick_delete_unzip: bool,
    #[serde(default)]
    pub quick_fast_unzip: bool,
    #[serde(default = "default_true")]
    pub quick_keep_top_dir: bool,
    #[serde(default = "default_true")]
    pub quick_keep_mtime_unzip: bool,

    // Default Apps & desired archive manager ("open w/" button)
    #[serde(default)]
    pub desired_manager_id: Option<String>,
    #[serde(default)]
    pub custom_managers: Vec<CustomManagerEntry>,
    #[serde(default)]
    pub hidden_managers: Vec<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            delete_zip: true,
            fast_zip: false,
            predict_ext: true,
            keep_mtime_zip: true,
            single_folder_zip: false,
            delete_unzip: true,
            fast_unzip: false,
            keep_top_dir: true,
            keep_mtime_unzip: true,
            always_on_top: false,
            start_as_admin: false,
            use_binary_units: true,
            quick_delete_unzip: true,
            quick_fast_unzip: false,
            quick_keep_top_dir: true,
            quick_keep_mtime_unzip: true,
            desired_manager_id: None,
            custom_managers: Vec::new(),
            hidden_managers: Vec::new(),
        }
    }
}

impl AppSettings {
    pub fn app_dir() -> Option<PathBuf> {
        let app_data = std::env::var_os("APPDATA")?;
        Some(PathBuf::from(app_data).join("ArchiveHelper"))
    }

    fn settings_path() -> Option<PathBuf> {
        Some(Self::app_dir()?.join("settings.json"))
    }

    pub fn load() -> Self {
        if let Some(path) = Self::settings_path() {
            if path.exists() {
                if let Ok(data) = fs::read_to_string(&path) {
                    if let Ok(settings) = serde_json::from_str::<AppSettings>(&data) {
                        return settings;
                    }
                }
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        if let Some(path) = Self::settings_path() {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string_pretty(self) {
                let _ = fs::write(path, json);
            }
        }
    }
}

/// Lightweight startup cache for Quick-Open stored alongside `settings.json`
/// in `%APPDATA%\ArchiveHelper\quick_cache.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
pub struct QuickOpenCache {
    #[serde(default)]
    pub desired_id: Option<String>,
    #[serde(default)]
    pub desired_name: Option<String>,
    #[serde(default)]
    pub desired_exe_path: Option<String>,
    #[serde(default)]
    pub ui_font_family: Option<String>,
}

impl QuickOpenCache {
    fn cache_path() -> Option<PathBuf> {
        Some(AppSettings::app_dir()?.join("quick_cache.json"))
    }

    pub fn load() -> Self {
        if let Some(path) = Self::cache_path() {
            if let Ok(data) = fs::read_to_string(&path) {
                if let Ok(cache) = serde_json::from_str::<QuickOpenCache>(&data) {
                    return cache;
                }
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        if let Some(path) = Self::cache_path() {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string(self) {
                let _ = fs::write(path, json);
            }
        }
    }
}
