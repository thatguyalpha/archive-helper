use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

use crate::batch::{AppEvent, EventSink};

const LATEST_RELEASE_API_URL: &str =
    "https://api.github.com/repos/thatguyalpha/archive-helper/releases/latest";
const STARTUP_CHECK_DELAY: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_secs(2 * 60 * 60);
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMode {
    Installed,
    Portable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    Available,
    Downloading,
    Downloaded,
    Error,
}

#[derive(Debug, Clone)]
pub struct UpdateStatePayload {
    pub mode: InstallMode,
    pub status: UpdateStatus,
    pub available_version: Option<String>,
    pub download_percent: Option<u8>,
    pub error_message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitHubReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    assets: Vec<GitHubReleaseAsset>,
}

pub struct UpdaterManager {
    runtime: tokio::runtime::Runtime,
    inner: Arc<Mutex<UpdaterInner>>,
    sink: EventSink,
}

struct UpdaterInner {
    mode: InstallMode,
    status: UpdateStatus,
    current_version: String,
    available_version: Option<String>,
    download_percent: Option<u8>,
    error_message: Option<String>,
    download_url: Option<String>,
    expected_sha256: Option<String>,
    installed_staged_path: Option<PathBuf>,
    portable_staged_path: Option<PathBuf>,
}

impl UpdaterManager {
    pub fn new(sink: EventSink) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("Failed to create tokio runtime");

        let mode = detect_install_mode();
        let inner = Arc::new(Mutex::new(UpdaterInner {
            mode,
            status: UpdateStatus::Idle,
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            available_version: None,
            download_percent: None,
            error_message: None,
            download_url: None,
            expected_sha256: None,
            installed_staged_path: None,
            portable_staged_path: None,
        }));

        let mgr = Self {
            runtime,
            inner,
            sink,
        };
        if cfg!(not(debug_assertions)) {
            mgr.start_background_poller();
        }
        mgr
    }

    fn start_background_poller(&self) {
        let inner = self.inner.clone();
        let sink = self.sink.clone();
        self.runtime.spawn(async move {
            tokio::time::sleep(STARTUP_CHECK_DELAY).await;
            loop {
                let _ = check_for_update_inner(&inner, &sink, true).await;
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        });
    }

    pub fn trigger_download(&self) {
        let inner = self.inner.clone();
        let sink = self.sink.clone();
        self.runtime.spawn(async move {
            let _ = download_update_inner(&inner, &sink).await;
        });
    }

    pub fn trigger_install(&self, exit_fn: impl FnOnce() + Send + 'static) {
        let inner = self.inner.clone();
        let sink = self.sink.clone();
        self.runtime.spawn(async move {
            if install_update_inner(&inner, &sink).await.is_ok() {
                exit_fn();
            }
        });
    }
}

impl UpdaterInner {
    fn to_payload(&self) -> UpdateStatePayload {
        UpdateStatePayload {
            mode: self.mode,
            status: self.status,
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

pub fn has_portable_update_backup() -> bool {
    std::env::current_exe()
        .ok()
        .filter(|exe| !is_installed_exe_path(exe))
        .and_then(|exe| portable_artifact_paths(&exe))
        .is_some_and(|(_, old_path)| old_path.exists())
}

fn allow_set_foreground(pid: u32) {
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid);
    }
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

pub fn parse_sha256_digest(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix("sha256:").unwrap_or(trimmed);
    if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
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

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("ArchiveHelper/", env!("CARGO_PKG_VERSION")))
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {e}"))
}

struct FoundUpdate {
    version: String,
    url: String,
    expected_sha256: Option<String>,
}

async fn check_for_update_inner(
    inner: &Arc<Mutex<UpdaterInner>>,
    sink: &EventSink,
    quiet: bool,
) -> Result<(), String> {
    let (mode, current_version) = {
        let mut guard = inner.lock().await;
        if matches!(
            guard.status,
            UpdateStatus::Checking | UpdateStatus::Downloading | UpdateStatus::Downloaded
        ) {
            return Ok(());
        }
        guard.status = UpdateStatus::Checking;
        guard.error_message = None;
        sink(AppEvent::UpdateState(guard.to_payload()));
        (guard.mode, guard.current_version.clone())
    };

    let check_result = check_manifest(mode, &current_version).await;

    let mut guard = inner.lock().await;
    match check_result {
        Ok(Some(found)) => {
            guard.status = UpdateStatus::Available;
            guard.available_version = Some(found.version);
            guard.download_percent = None;
            guard.error_message = None;
            guard.download_url = Some(found.url);
            guard.expected_sha256 = found.expected_sha256;
            guard.installed_staged_path = None;
            guard.portable_staged_path = None;
            sink(AppEvent::UpdateState(guard.to_payload()));
            Ok(())
        }
        Ok(None) => {
            guard.status = UpdateStatus::Idle;
            guard.available_version = None;
            guard.download_percent = None;
            guard.error_message = None;
            sink(AppEvent::UpdateState(guard.to_payload()));
            Ok(())
        }
        Err(err) => {
            guard.status = if quiet {
                UpdateStatus::Idle
            } else {
                UpdateStatus::Error
            };
            guard.error_message = if quiet { None } else { Some(err.clone()) };
            sink(AppEvent::UpdateState(guard.to_payload()));
            if quiet {
                Ok(())
            } else {
                Err(err)
            }
        }
    }
}

async fn check_manifest(mode: InstallMode, current_version: &str) -> Result<Option<FoundUpdate>, String> {
    let client = http_client()?;
    let resp = client
        .get(LATEST_RELEASE_API_URL)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("Update check failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Update check returned HTTP {}", resp.status()));
    }
    let body = resp
        .text()
        .await
        .map_err(|e| format!("Failed to read update release metadata: {e}"))?;
    let release: GitHubRelease = serde_json::from_str(&body)
        .map_err(|e| format!("Invalid update release metadata: {e}"))?;
    select_update_from_release(mode, current_version, &release)
}

fn select_update_from_release(
    mode: InstallMode,
    current_version: &str,
    release: &GitHubRelease,
) -> Result<Option<FoundUpdate>, String> {
    let Some(ver) = is_newer_version(current_version, &release.tag_name)? else {
        return Ok(None);
    };

    let asset = match mode {
        InstallMode::Installed => release
            .assets
            .iter()
            .find(|a| a.name.ends_with("-setup.exe"))
            .ok_or_else(|| "Missing Windows installer asset in release".to_string())?,
        InstallMode::Portable => release
            .assets
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case("ArchiveHelper.exe"))
            .ok_or_else(|| "Missing ArchiveHelper.exe asset in release".to_string())?,
    };

    Ok(Some(FoundUpdate {
        version: ver,
        url: asset.browser_download_url.clone(),
        expected_sha256: asset.digest.as_deref().and_then(parse_sha256_digest),
    }))
}

async fn download_update_inner(
    inner: &Arc<Mutex<UpdaterInner>>,
    sink: &EventSink,
) -> Result<(), String> {
    let (mode, url, expected_sha256) = {
        let mut guard = inner.lock().await;
        if matches!(guard.status, UpdateStatus::Downloaded | UpdateStatus::Downloading) {
            return Ok(());
        }
        let Some(url) = guard.download_url.clone() else {
            return Err("No update available to download".to_string());
        };
        let mode = guard.mode;
        let expected_sha256 = guard.expected_sha256.clone();
        guard.status = UpdateStatus::Downloading;
        guard.download_percent = Some(0);
        guard.error_message = None;
        sink(AppEvent::UpdateState(guard.to_payload()));
        (mode, url, expected_sha256)
    };

    match mode {
        InstallMode::Installed => {
            let res = download_installer(inner, sink, &url).await;
            let mut guard = inner.lock().await;
            match res {
                Ok(path) => {
                    guard.installed_staged_path = Some(path);
                    guard.status = UpdateStatus::Downloaded;
                    guard.download_percent = Some(100);
                    guard.error_message = None;
                    sink(AppEvent::UpdateState(guard.to_payload()));
                    Ok(())
                }
                Err(msg) => {
                    guard.installed_staged_path = None;
                    guard.status = UpdateStatus::Available;
                    guard.download_percent = None;
                    guard.error_message = Some(msg.clone());
                    sink(AppEvent::UpdateState(guard.to_payload()));
                    Err(msg)
                }
            }
        }
        InstallMode::Portable => {
            let res = download_portable_exe(inner, sink, &url, expected_sha256.as_deref()).await;
            let mut guard = inner.lock().await;
            match res {
                Ok(staged_path) => {
                    guard.portable_staged_path = Some(staged_path);
                    guard.status = UpdateStatus::Downloaded;
                    guard.download_percent = Some(100);
                    guard.error_message = None;
                    sink(AppEvent::UpdateState(guard.to_payload()));
                    Ok(())
                }
                Err(msg) => {
                    guard.portable_staged_path = None;
                    guard.status = UpdateStatus::Available;
                    guard.download_percent = None;
                    guard.error_message = Some(msg.clone());
                    sink(AppEvent::UpdateState(guard.to_payload()));
                    Err(msg)
                }
            }
        }
    }
}

async fn download_installer(
    inner: &Arc<Mutex<UpdaterInner>>,
    sink: &EventSink,
    url: &str,
) -> Result<PathBuf, String> {
    let dest = std::env::temp_dir().join("ArchiveHelper-update-setup.exe");
    let client = http_client()?;
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Download returned HTTP {}", resp.status()));
    }

    let total_len = resp.content_length().filter(|&n| n > 0);
    let _ = std::fs::remove_file(&dest);
    let mut file =
        std::fs::File::create(&dest).map_err(|e| format!("Failed creating installer: {e}"))?;
    let mut downloaded: u64 = 0;
    let mut last_pct: u8 = 0;

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Download interrupted: {e}"))?
    {
        file.write_all(&chunk)
            .map_err(|e| format!("Failed writing installer: {e}"))?;
        downloaded += chunk.len() as u64;
        if let Some(total) = total_len {
            let pct = ((downloaded.saturating_mul(100)) / total).min(100) as u8;
            if pct != last_pct {
                last_pct = pct;
                let mut guard = inner.lock().await;
                guard.download_percent = Some(pct);
                sink(AppEvent::UpdateState(guard.to_payload()));
            }
        }
    }
    file.flush()
        .map_err(|e| format!("Failed flushing installer: {e}"))?;
    Ok(dest)
}

async fn download_portable_exe(
    inner: &Arc<Mutex<UpdaterInner>>,
    sink: &EventSink,
    exe_url: &str,
    expected_sha256: Option<&str>,
) -> Result<PathBuf, String> {
    let exe_path =
        std::env::current_exe().map_err(|e| format!("Failed to locate executable: {e}"))?;
    let (new_path, _) = portable_artifact_paths(&exe_path)
        .ok_or_else(|| "Failed to resolve staging path".to_string())?;

    let client = http_client()?;
    let mut resp = client
        .get(exe_url)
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
                    let mut guard = inner.lock().await;
                    guard.download_percent = Some(pct);
                    sink(AppEvent::UpdateState(guard.to_payload()));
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

    if let Some(expected_sha) = expected_sha256 {
        let actual_sha = format_sha256_hex(&hasher.finalize());
        if actual_sha != expected_sha {
            drop(file);
            let _ = std::fs::remove_file(&new_path);
            return Err("Downloaded executable failed SHA-256 verification".to_string());
        }
    }

    Ok(new_path)
}

async fn install_update_inner(
    inner: &Arc<Mutex<UpdaterInner>>,
    sink: &EventSink,
) -> Result<(), String> {
    let guard = inner.lock().await;
    if guard.status != UpdateStatus::Downloaded {
        return Err("No downloaded update is ready to install".to_string());
    }

    match guard.mode {
        InstallMode::Installed => {
            let Some(path) = guard.installed_staged_path.clone() else {
                return Err("Missing downloaded installer".to_string());
            };
            drop(guard);
            match std::process::Command::new(&path).arg("/S").spawn() {
                Ok(child) => {
                    allow_set_foreground(child.id());
                }
                Err(e) => {
                    let msg = format!("Install failed: {e}");
                    let mut g = inner.lock().await;
                    g.error_message = Some(msg.clone());
                    sink(AppEvent::UpdateState(g.to_payload()));
                    return Err(msg);
                }
            }
            Ok(())
        }
        InstallMode::Portable => {
            let Some(staged_path) = guard.portable_staged_path.clone() else {
                return Err("Missing staged portable executable".to_string());
            };
            drop(guard);
            replace_and_relaunch_portable(&staged_path)
        }
    }
}

fn replace_and_relaunch_portable(staged_path: &Path) -> Result<(), String> {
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

    match std::process::Command::new(&exe_path).arg("--focus").spawn() {
        Ok(child) => {
            allow_set_foreground(child.id());
        }
        Err(e) => {
            let _ = std::fs::rename(&exe_path, staged_path);
            let _ = std::fs::rename(&old_path, &exe_path);
            return Err(format!("Failed to launch updated executable: {e}"));
        }
    }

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
    fn test_parse_sha256_digest() {
        let hash = "a".repeat(64);
        assert_eq!(
            parse_sha256_digest(&format!("sha256:{hash}")),
            Some(hash.clone())
        );
        assert_eq!(
            parse_sha256_digest(&format!("  {} \r\n", hash.to_uppercase())),
            Some(hash)
        );
        assert_eq!(parse_sha256_digest("not-a-hash"), None);
    }

    #[test]
    fn test_select_update_from_release() {
        let release = GitHubRelease {
            tag_name: "v0.4.2".to_string(),
            assets: vec![
                GitHubReleaseAsset {
                    name: "ArchiveHelper.exe".to_string(),
                    browser_download_url: "https://example.com/ArchiveHelper.exe".to_string(),
                    digest: Some(format!("sha256:{}", "b".repeat(64))),
                },
                GitHubReleaseAsset {
                    name: "ArchiveHelper_0.4.2_x64-setup.exe".to_string(),
                    browser_download_url: "https://example.com/setup.exe".to_string(),
                    digest: Some(format!("sha256:{}", "c".repeat(64))),
                },
            ],
        };

        let installed = select_update_from_release(InstallMode::Installed, "0.4.1", &release)
            .unwrap()
            .unwrap();
        assert_eq!(installed.version, "0.4.2");
        assert_eq!(installed.url, "https://example.com/setup.exe");
        assert_eq!(installed.expected_sha256, Some("c".repeat(64)));

        let portable = select_update_from_release(InstallMode::Portable, "0.4.1", &release)
            .unwrap()
            .unwrap();
        assert_eq!(portable.version, "0.4.2");
        assert_eq!(portable.url, "https://example.com/ArchiveHelper.exe");
        assert_eq!(portable.expected_sha256, Some("b".repeat(64)));

        assert!(
            select_update_from_release(InstallMode::Portable, "0.4.2", &release)
                .unwrap()
                .is_none()
        );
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
