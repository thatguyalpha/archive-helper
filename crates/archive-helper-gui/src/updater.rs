use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::sync::Mutex;

const LATEST_JSON_URL: &str =
    "https://github.com/thatguyalpha/archive-helper/releases/latest/download/latest.json";
const RELEASES_DOWNLOAD_BASE: &str =
    "https://github.com/thatguyalpha/archive-helper/releases/download";
const STARTUP_CHECK_DELAY: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_secs(2 * 60 * 60);
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallMode {
    Installed,
    Portable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateStatus {
    Idle,
    Checking,
    Available,
    Downloading,
    Downloaded,
    Error,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatePayload {
    pub mode: InstallMode,
    pub status: UpdateStatus,
    pub current_version: String,
    pub available_version: Option<String>,
    pub download_percent: Option<u8>,
    pub error_message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RemoteManifest {
    version: String,
}

pub struct UpdaterManager {
    inner: Mutex<UpdaterInner>,
}

struct UpdaterInner {
    mode: InstallMode,
    status: UpdateStatus,
    current_version: String,
    available_version: Option<String>,
    download_percent: Option<u8>,
    error_message: Option<String>,
    installed_update: Option<Update>,
    installed_bytes: Option<Vec<u8>>,
    portable_version_tag: Option<String>,
    portable_staged_path: Option<PathBuf>,
}

impl UpdaterManager {
    pub fn new() -> Self {
        let mode = detect_install_mode();
        Self {
            inner: Mutex::new(UpdaterInner {
                mode,
                status: UpdateStatus::Idle,
                current_version: env!("CARGO_PKG_VERSION").to_string(),
                available_version: None,
                download_percent: None,
                error_message: None,
                installed_update: None,
                installed_bytes: None,
                portable_version_tag: None,
                portable_staged_path: None,
            }),
        }
    }

    pub async fn snapshot(&self) -> UpdateStatePayload {
        self.inner.lock().await.to_payload()
    }
}

impl UpdaterInner {
    fn to_payload(&self) -> UpdateStatePayload {
        UpdateStatePayload {
            mode: self.mode,
            status: self.status,
            current_version: self.current_version.clone(),
            available_version: self.available_version.clone(),
            download_percent: self.download_percent,
            error_message: self.error_message.clone(),
        }
    }
}

pub fn detect_install_mode() -> InstallMode {
    match std::env::current_exe() {
        Ok(exe) if is_installed_exe_path(&exe) => InstallMode::Installed,
        _ => InstallMode::Portable,
    }
}

pub fn is_installed_exe_path(exe_path: &Path) -> bool {
    exe_path
        .parent()
        .map(|dir| dir.join("uninstall.exe").exists())
        .unwrap_or(false)
}

fn portable_artifact_paths(exe_path: &Path) -> Option<(PathBuf, PathBuf)> {
    let file_name = exe_path.file_name()?.to_string_lossy();
    let parent = exe_path.parent()?;
    let new_path = parent.join(format!("{file_name}.new"));
    let old_path = parent.join(format!("{file_name}.old"));
    Some((new_path, old_path))
}

pub fn cleanup_portable_update_artifacts() {
    if let Ok(exe_path) = std::env::current_exe() {
        if is_installed_exe_path(&exe_path) {
            return;
        }
        if let Some((new_path, old_path)) = portable_artifact_paths(&exe_path) {
            let _ = std::fs::remove_file(&new_path);
            for _ in 0..10 {
                if !old_path.exists() || std::fs::remove_file(&old_path).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

pub fn parse_remote_version(raw: &str) -> Result<semver::Version, String> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    semver::Version::parse(trimmed).map_err(|e| format!("Invalid version '{raw}': {e}"))
}

pub fn is_newer_version(current: &str, remote: &str) -> Result<Option<String>, String> {
    let cur = parse_remote_version(current)?;
    let rem = parse_remote_version(remote)?;
    if rem > cur {
        Ok(Some(rem.to_string()))
    } else {
        Ok(None)
    }
}

pub fn parse_sha256_file(contents: &str) -> Option<String> {
    let token = contents.split_whitespace().next()?.trim();
    if token.len() == 64 && token.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(token.to_ascii_lowercase())
    } else {
        None
    }
}

fn format_sha256_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn emit_state(app: &AppHandle, payload: &UpdateStatePayload) {
    let _ = app.emit("update-state", payload);
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("ArchiveHelper/", env!("CARGO_PKG_VERSION")))
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {e}"))
}

pub fn start_background_poller(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(STARTUP_CHECK_DELAY).await;
        loop {
            let _ = check_for_update_inner(&app, true).await;
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    });
}

pub async fn check_for_update_inner(
    app: &AppHandle,
    quiet: bool,
) -> Result<UpdateStatePayload, String> {
    let manager = app.state::<crate::state::AppState>().updater.clone();

    let mode = {
        let mut guard = manager.inner.lock().await;
        if matches!(
            guard.status,
            UpdateStatus::Checking | UpdateStatus::Downloading | UpdateStatus::Downloaded
        ) {
            return Ok(guard.to_payload());
        }
        guard.status = UpdateStatus::Checking;
        guard.error_message = None;
        let payload = guard.to_payload();
        emit_state(app, &payload);
        guard.mode
    };

    let check_result: Result<Option<FoundUpdate>, String> = match mode {
        InstallMode::Installed => check_installed(app).await,
        InstallMode::Portable => check_portable().await,
    };

    let mut guard = manager.inner.lock().await;
    match check_result {
        Ok(Some(found)) => {
            guard.status = UpdateStatus::Available;
            guard.available_version = Some(found.version.clone());
            guard.download_percent = None;
            guard.error_message = None;
            match found.kind {
                FoundKind::Installed(update) => {
                    guard.installed_update = Some(update);
                    guard.installed_bytes = None;
                }
                FoundKind::Portable { version_tag } => {
                    guard.portable_version_tag = Some(version_tag);
                    guard.portable_staged_path = None;
                }
            }
            let payload = guard.to_payload();
            emit_state(app, &payload);
            Ok(payload)
        }
        Ok(None) => {
            guard.status = UpdateStatus::Idle;
            guard.available_version = None;
            guard.download_percent = None;
            guard.error_message = None;
            guard.installed_update = None;
            guard.installed_bytes = None;
            guard.portable_version_tag = None;
            guard.portable_staged_path = None;
            let payload = guard.to_payload();
            emit_state(app, &payload);
            Ok(payload)
        }
        Err(err) => {
            guard.status = if quiet {
                UpdateStatus::Idle
            } else {
                UpdateStatus::Error
            };
            guard.error_message = if quiet { None } else { Some(err.clone()) };
            let payload = guard.to_payload();
            emit_state(app, &payload);
            if quiet {
                Ok(payload)
            } else {
                Err(err)
            }
        }
    }
}

enum FoundKind {
    Installed(Update),
    Portable { version_tag: String },
}

struct FoundUpdate {
    version: String,
    kind: FoundKind,
}

async fn check_installed(app: &AppHandle) -> Result<Option<FoundUpdate>, String> {
    let updater = app
        .updater()
        .map_err(|e| format!("Failed to initialize updater: {e}"))?;
    match updater.check().await {
        Ok(Some(update)) => Ok(Some(FoundUpdate {
            version: update.version.clone(),
            kind: FoundKind::Installed(update),
        })),
        Ok(None) => Ok(None),
        Err(e) => Err(format!("Update check failed: {e}")),
    }
}

async fn check_portable() -> Result<Option<FoundUpdate>, String> {
    let client = http_client()?;
    let resp = client
        .get(LATEST_JSON_URL)
        .send()
        .await
        .map_err(|e| format!("Update check failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Update manifest returned HTTP {}", resp.status()));
    }
    let body = resp
        .text()
        .await
        .map_err(|e| format!("Failed to read update manifest: {e}"))?;
    let manifest: RemoteManifest =
        serde_json::from_str(&body).map_err(|e| format!("Invalid update manifest: {e}"))?;
    match is_newer_version(env!("CARGO_PKG_VERSION"), &manifest.version)? {
        Some(ver) => Ok(Some(FoundUpdate {
            version: ver.clone(),
            kind: FoundKind::Portable {
                version_tag: format!("v{ver}"),
            },
        })),
        None => Ok(None),
    }
}

pub async fn download_update_inner(app: &AppHandle) -> Result<UpdateStatePayload, String> {
    let manager = app.state::<crate::state::AppState>().updater.clone();

    enum DownloadTarget {
        Installed(Update),
        Portable { version_tag: String },
    }

    let target = {
        let mut guard = manager.inner.lock().await;
        if guard.status == UpdateStatus::Downloaded {
            return Ok(guard.to_payload());
        }
        if guard.status == UpdateStatus::Downloading {
            return Ok(guard.to_payload());
        }
        let target = match guard.mode {
            InstallMode::Installed => {
                let Some(update) = guard.installed_update.clone() else {
                    return Err("No update available to download".to_string());
                };
                DownloadTarget::Installed(update)
            }
            InstallMode::Portable => {
                let Some(version_tag) = guard.portable_version_tag.clone() else {
                    return Err("No portable update available to download".to_string());
                };
                DownloadTarget::Portable { version_tag }
            }
        };
        guard.status = UpdateStatus::Downloading;
        guard.download_percent = Some(0);
        guard.error_message = None;
        let payload = guard.to_payload();
        emit_state(app, &payload);
        target
    };

    match target {
        DownloadTarget::Installed(update) => {
            let mut downloaded: u64 = 0;
            let mut last_pct: u8 = 0;
            let app_clone = app.clone();
            let manager_clone = manager.clone();

            let res = update
                .download(
                    |chunk_len, content_len| {
                        downloaded += chunk_len as u64;
                        if let Some(total) = content_len.filter(|&t| t > 0) {
                            let pct = ((downloaded.saturating_mul(100)) / total).min(100) as u8;
                            if pct != last_pct {
                                last_pct = pct;
                                if let Ok(mut guard) = manager_clone.inner.try_lock() {
                                    guard.download_percent = Some(pct);
                                    let payload = guard.to_payload();
                                    emit_state(&app_clone, &payload);
                                }
                            }
                        }
                    },
                    || {},
                )
                .await;

            let mut guard = manager.inner.lock().await;
            match res {
                Ok(bytes) => {
                    guard.installed_bytes = Some(bytes);
                    guard.status = UpdateStatus::Downloaded;
                    guard.download_percent = Some(100);
                    guard.error_message = None;
                    let payload = guard.to_payload();
                    emit_state(app, &payload);
                    Ok(payload)
                }
                Err(e) => {
                    let msg = format!("Download failed: {e}");
                    guard.status = UpdateStatus::Available;
                    guard.download_percent = None;
                    guard.error_message = Some(msg.clone());
                    let payload = guard.to_payload();
                    emit_state(app, &payload);
                    Err(msg)
                }
            }
        }
        DownloadTarget::Portable { version_tag } => {
            let res = download_portable_exe(app, &manager, &version_tag).await;
            let mut guard = manager.inner.lock().await;
            match res {
                Ok(staged_path) => {
                    guard.portable_staged_path = Some(staged_path);
                    guard.status = UpdateStatus::Downloaded;
                    guard.download_percent = Some(100);
                    guard.error_message = None;
                    let payload = guard.to_payload();
                    emit_state(app, &payload);
                    Ok(payload)
                }
                Err(msg) => {
                    guard.portable_staged_path = None;
                    guard.status = UpdateStatus::Available;
                    guard.download_percent = None;
                    guard.error_message = Some(msg.clone());
                    let payload = guard.to_payload();
                    emit_state(app, &payload);
                    Err(msg)
                }
            }
        }
    }
}

async fn download_portable_exe(
    app: &AppHandle,
    manager: &Arc<UpdaterManager>,
    version_tag: &str,
) -> Result<PathBuf, String> {
    let exe_path =
        std::env::current_exe().map_err(|e| format!("Failed to locate executable: {e}"))?;
    let (new_path, _) = portable_artifact_paths(&exe_path)
        .ok_or_else(|| "Failed to resolve staging path".to_string())?;

    let client = http_client()?;
    let sha_url = format!("{RELEASES_DOWNLOAD_BASE}/{version_tag}/ArchiveHelper.exe.sha256");
    let exe_url = format!("{RELEASES_DOWNLOAD_BASE}/{version_tag}/ArchiveHelper.exe");

    let sha_resp = client
        .get(&sha_url)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch checksum: {e}"))?;
    if !sha_resp.status().is_success() {
        return Err(format!("Checksum fetch returned HTTP {}", sha_resp.status()));
    }
    let sha_text = sha_resp
        .text()
        .await
        .map_err(|e| format!("Failed to read checksum: {e}"))?;
    let expected_sha = parse_sha256_file(&sha_text)
        .ok_or_else(|| "Invalid SHA-256 checksum file".to_string())?;

    let mut resp = client
        .get(&exe_url)
        .send()
        .await
        .map_err(|e| format!("Download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Download returned HTTP {}", resp.status()));
    }

    let total_len = resp.content_length().filter(|&n| n > 0);
    let _ = std::fs::remove_file(&new_path);
    let mut file = std::fs::File::create(&new_path)
        .map_err(|e| format!("Failed to create staging file: {e}"))?;

    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_pct: u8 = 0;

    let stream_res: Result<(), String> = async {
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("Download interrupted: {e}"))?
        {
            file.write_all(&chunk)
                .map_err(|e| format!("Failed writing update: {e}"))?;
            hasher.update(&chunk);
            downloaded += chunk.len() as u64;

            if let Some(total) = total_len {
                let pct = ((downloaded.saturating_mul(100)) / total).min(100) as u8;
                if pct != last_pct {
                    last_pct = pct;
                    let mut guard = manager.inner.lock().await;
                    guard.download_percent = Some(pct);
                    let payload = guard.to_payload();
                    emit_state(app, &payload);
                }
            }
        }
        file.flush()
            .map_err(|e| format!("Failed flushing update: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("Failed syncing update: {e}"))?;
        Ok(())
    }
    .await;

    if let Err(err) = stream_res {
        drop(file);
        let _ = std::fs::remove_file(&new_path);
        return Err(err);
    }

    let actual_sha = format_sha256_hex(&hasher.finalize());
    if actual_sha != expected_sha {
        drop(file);
        let _ = std::fs::remove_file(&new_path);
        return Err("Downloaded executable failed SHA-256 verification".to_string());
    }

    Ok(new_path)
}

pub async fn install_update_inner(app: &AppHandle) -> Result<(), String> {
    let manager = app.state::<crate::state::AppState>().updater.clone();
    let mut guard = manager.inner.lock().await;
    if guard.status != UpdateStatus::Downloaded {
        return Err("No downloaded update is ready to install".to_string());
    }

    match guard.mode {
        InstallMode::Installed => {
            let Some(update) = guard.installed_update.take() else {
                return Err("Missing update handle".to_string());
            };
            let Some(bytes) = guard.installed_bytes.take() else {
                guard.installed_update = Some(update);
                return Err("Missing downloaded installer bytes".to_string());
            };
            if let Err(e) = update.install(bytes) {
                let msg = format!("Install failed: {e}");
                guard.installed_update = Some(update);
                guard.error_message = Some(msg.clone());
                let payload = guard.to_payload();
                emit_state(app, &payload);
                return Err(msg);
            }
            Ok(())
        }
        InstallMode::Portable => {
            let Some(staged_path) = guard.portable_staged_path.clone() else {
                return Err("Missing staged portable executable".to_string());
            };
            drop(guard);
            replace_and_relaunch_portable(app, &staged_path)
        }
    }
}

fn replace_and_relaunch_portable(app: &AppHandle, staged_path: &Path) -> Result<(), String> {
    if !staged_path.exists() {
        return Err("Staged executable no longer exists".to_string());
    }
    let exe_path =
        std::env::current_exe().map_err(|e| format!("Failed to locate current executable: {e}"))?;
    let (_, old_path) = portable_artifact_paths(&exe_path)
        .ok_or_else(|| "Failed to resolve backup executable path".to_string())?;

    if old_path.exists() {
        let _ = std::fs::remove_file(&old_path);
    }

    std::fs::rename(&exe_path, &old_path)
        .map_err(|e| format!("Failed to move running executable: {e}"))?;

    if let Err(e) = std::fs::rename(staged_path, &exe_path) {
        let _ = std::fs::rename(&old_path, &exe_path);
        return Err(format!("Failed to place updated executable: {e}"));
    }

    if let Err(e) = std::process::Command::new(&exe_path).spawn() {
        let _ = std::fs::rename(&exe_path, staged_path);
        let _ = std::fs::rename(&old_path, &exe_path);
        return Err(format!("Failed to launch updated executable: {e}"));
    }

    app.exit(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_newer_version() {
        assert_eq!(
            is_newer_version("0.3.1", "0.3.2").unwrap(),
            Some("0.3.2".to_string())
        );
        assert_eq!(
            is_newer_version("0.3.1", "v0.4.0").unwrap(),
            Some("0.4.0".to_string())
        );
        assert_eq!(is_newer_version("0.3.1", "0.3.1").unwrap(), None);
        assert_eq!(is_newer_version("0.4.0", "0.3.9").unwrap(), None);
    }

    #[test]
    fn test_parse_sha256_file() {
        let hash = "a".repeat(64);
        assert_eq!(
            parse_sha256_file(&format!("{hash}  ArchiveHelper.exe\n")),
            Some(hash.clone())
        );
        assert_eq!(
            parse_sha256_file(&format!("  {} \r\n", hash.to_uppercase())),
            Some(hash)
        );
        assert_eq!(parse_sha256_file("not-a-hash"), None);
    }

    #[test]
    fn test_is_installed_exe_path() {
        let dir = std::env::temp_dir().join(format!(
            "archive_helper_updater_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("ArchiveHelper.exe");
        std::fs::write(&exe, b"stub").unwrap();
        assert!(!is_installed_exe_path(&exe));

        std::fs::write(dir.join("uninstall.exe"), b"stub").unwrap();
        assert!(is_installed_exe_path(&exe));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
