use crate::state::{AppSettings, AppState};
use archive_helper_core::batch::{BatchCoordinator, BatchTask, BatchTaskResult};
use archive_helper_core::extract::UnzipOptions;
use archive_helper_core::fs::validate_archive_name as core_validate_archive_name;
use archive_helper_core::progress::{CancellationToken, OperationStage};
use archive_helper_core::scanner::{compute_selection_root, PreScanResult};
use archive_helper_core::zip::ZipOptions;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Debug, Clone, Serialize)]
pub struct QueueItemInit {
    pub id: String,
    pub name: String,
    pub path: String,
    pub total_bytes: u64,
    pub total_files: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct BatchInitPayload {
    pub is_zip: bool,
    pub total_items: usize,
    pub grand_total_bytes: u64,
    pub grand_total_files: usize,
    pub items: Vec<QueueItemInit>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ItemCompletedPayload {
    pub id: String,
    pub success: bool,
    pub bytes: u64,
    pub files: usize,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProgressPayload {
    pub id: String,
    pub stage: String,
    pub bytes_processed: u64,
    pub total_bytes: u64,
    pub files_processed: usize,
    pub total_files: usize,
    pub current_item_name: Option<String>,
    pub current_file_name: Option<String>,
    pub bytes_per_sec: f64,
    pub item_index: usize,
    pub total_items: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompletedPayload {
    pub success: bool,
    pub is_zip: bool,
    pub total_bytes: u64,
    pub total_files: usize,
    pub items_completed: usize,
    pub total_items: usize,
    pub error_message: Option<String>,
}

fn quick_scan_zip(path: &Path) -> (u64, usize) {
    archive_helper_core::inspect_zip(path).unwrap_or((0, 0))
}

fn quick_scan_folder(path: &Path) -> (u64, usize) {
    if path.is_file() {
        if archive_helper_core::is_archive_helper_temp_file(path) {
            return (0, 0);
        }
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        return (size, 1);
    }
    if let Ok(res) = archive_helper_core::scan_sources(&[path.to_path_buf()], false) {
        return (res.total_bytes, res.total_files);
    }
    (0, 0)
}

fn scan_zip_source(path: &Path, predict_ext: bool) -> (u64, usize, Option<PreScanResult>) {
    match archive_helper_core::scan_sources(&[path.to_path_buf()], predict_ext) {
        Ok(res) => (res.total_bytes, res.total_files, Some(res)),
        Err(_) => (0, 0, None),
    }
}

fn parallel_scan_items<T, F>(items: &[String], fast: bool, scan_fn: F) -> Vec<T>
where
    T: Send + Clone + Default,
    F: Fn(&Path) -> T + Sync,
{
    if !fast || items.len() <= 1 {
        return items.iter().map(|p| scan_fn(Path::new(p))).collect();
    }

    let worker_count = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(4)
        .min(items.len())
        .max(1);

    let next_idx = AtomicUsize::new(0);
    let mut results = vec![T::default(); items.len()];

    std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            handles.push(s.spawn(|| {
                let mut local = Vec::new();
                loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= items.len() {
                        break;
                    }
                    let res = scan_fn(Path::new(&items[idx]));
                    local.push((idx, res));
                }
                local
            }));
        }
        for handle in handles {
            if let Ok(local) = handle.join() {
                for (idx, res) in local {
                    results[idx] = res;
                }
            }
        }
    });

    results
}

fn compute_concurrency_budget(fast: bool, task_count: usize) -> (usize, usize) {
    archive_helper_core::recommended_batch_concurrency(fast, task_count)
}

const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(40);

enum ProgressPollError {
    Timeout,
    Disconnected,
}

fn operation_stage_str(stage: OperationStage) -> &'static str {
    match stage {
        OperationStage::Scanning => "Scanning",
        OperationStage::Archiving => "Archiving",
        OperationStage::Extracting => "Extracting",
        OperationStage::Finalizing => "Finalizing",
        OperationStage::CleaningUp => "CleaningUp",
        OperationStage::Completed => "Completed",
        OperationStage::Failed => "Failed",
        OperationStage::Cancelled => "Cancelled",
    }
}

fn build_progress_payload(
    progress: archive_helper_core::progress::ProgressUpdate,
    item_index: usize,
    total_items: usize,
) -> ProgressPayload {
    ProgressPayload {
        id: progress.operation_id,
        stage: operation_stage_str(progress.stage).to_string(),
        bytes_processed: progress.bytes_processed,
        total_bytes: progress.total_bytes,
        files_processed: progress.files_processed,
        total_files: progress.total_files,
        current_item_name: Some(progress.item_name),
        current_file_name: progress.current_file,
        bytes_per_sec: progress.bytes_per_sec,
        item_index,
        total_items,
    }
}

fn flush_pending_progress<F>(
    pending: &mut HashMap<String, archive_helper_core::progress::ProgressUpdate>,
    completed_count: &AtomicUsize,
    total_items: usize,
    emit_fn: &mut F,
) where
    F: FnMut(ProgressPayload),
{
    if pending.is_empty() {
        return;
    }
    let item_index = completed_count.load(Ordering::Relaxed);
    for (_, progress) in pending.drain() {
        emit_fn(build_progress_payload(progress, item_index, total_items));
    }
}

fn run_progress_forwarder<R, E>(
    mut recv_next: R,
    completed_count: &AtomicUsize,
    total_items: usize,
    mut emit_fn: E,
) where
    R: FnMut(Option<Duration>) -> Result<archive_helper_core::progress::ProgressUpdate, ProgressPollError>,
    E: FnMut(ProgressPayload),
{
    let mut pending: HashMap<String, archive_helper_core::progress::ProgressUpdate> = HashMap::new();
    let mut last_emit = Instant::now() - PROGRESS_EMIT_INTERVAL;

    loop {
        if pending.is_empty() {
            match recv_next(None) {
                Ok(update) => {
                    if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
                        let item_index = completed_count.load(Ordering::Relaxed);
                        emit_fn(build_progress_payload(update, item_index, total_items));
                        last_emit = Instant::now();
                    } else {
                        pending.insert(update.operation_id.clone(), update);
                    }
                }
                Err(ProgressPollError::Timeout) => continue,
                Err(ProgressPollError::Disconnected) => break,
            }
        }

        while !pending.is_empty() {
            let elapsed = last_emit.elapsed();
            if elapsed >= PROGRESS_EMIT_INTERVAL {
                flush_pending_progress(&mut pending, completed_count, total_items, &mut emit_fn);
                last_emit = Instant::now();
                break;
            }
            let remaining = PROGRESS_EMIT_INTERVAL - elapsed;
            match recv_next(Some(remaining)) {
                Ok(update) => {
                    pending.insert(update.operation_id.clone(), update);
                }
                Err(ProgressPollError::Timeout) => {
                    flush_pending_progress(&mut pending, completed_count, total_items, &mut emit_fn);
                    last_emit = Instant::now();
                    break;
                }
                Err(ProgressPollError::Disconnected) => {
                    flush_pending_progress(&mut pending, completed_count, total_items, &mut emit_fn);
                    return;
                }
            }
        }
    }

    flush_pending_progress(&mut pending, completed_count, total_items, &mut emit_fn);
}

/// Natural alphanumeric comparison (e.g. "Pack 2" < "Pack 10", "682489" < "882538")
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let mut a_chars = a.chars().peekable();
    let mut b_chars = b.chars().peekable();

    while let (Some(&ca), Some(&cb)) = (a_chars.peek(), b_chars.peek()) {
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let mut num_a: u64 = 0;
            while let Some(&d) = a_chars.peek() {
                if d.is_ascii_digit() {
                    num_a = num_a
                        .saturating_mul(10)
                        .saturating_add((d as u8 - b'0') as u64);
                    a_chars.next();
                } else {
                    break;
                }
            }
            let mut num_b: u64 = 0;
            while let Some(&d) = b_chars.peek() {
                if d.is_ascii_digit() {
                    num_b = num_b
                        .saturating_mul(10)
                        .saturating_add((d as u8 - b'0') as u64);
                    b_chars.next();
                } else {
                    break;
                }
            }
            if num_a != num_b {
                return num_a.cmp(&num_b);
            }
        } else {
            let ca_lower: Vec<char> = ca.to_lowercase().collect();
            let cb_lower: Vec<char> = cb.to_lowercase().collect();
            if ca_lower != cb_lower {
                return ca_lower.cmp(&cb_lower);
            }
            a_chars.next();
            b_chars.next();
        }
    }
    a.len().cmp(&b.len())
}

fn sort_paths_naturally(items: &mut [String]) {
    items.sort_by(|a, b| {
        let name_a = Path::new(a)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let name_b = Path::new(b)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        natural_cmp(&name_a, &name_b)
    });
}

#[tauri::command]
pub fn load_settings(state: State<'_, AppState>) -> AppSettings {
    state.settings.lock().unwrap().clone()
}

#[tauri::command]
pub fn save_settings(state: State<'_, AppState>, settings: AppSettings) {
    settings.save();
    *state.settings.lock().unwrap() = settings;
}

#[tauri::command]
pub async fn pick_folder() -> Option<String> {
    tokio::task::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("Choose Destination Folder")
            .pick_folder()
            .map(|p| p.to_string_lossy().to_string())
    })
    .await
    .unwrap_or(None)
}

#[tauri::command]
pub fn get_default_zip_name(paths: Vec<String>) -> String {
    let path_bufs: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    if let Some(root) = compute_selection_root(&path_bufs) {
        if let Some(name) = root.file_name() {
            let s = name.to_string_lossy().to_string();
            if core_validate_archive_name(&s).is_ok() {
                return s;
            }
        }
    }
    "Archive".to_string()
}

#[tauri::command]
pub fn validate_archive_name(name: String) -> bool {
    core_validate_archive_name(&name).is_ok()
}

#[tauri::command]
pub fn cancel_operation(state: State<'_, AppState>) {
    if let Some(token) = state.current_cancel_token.lock().unwrap().as_ref() {
        token.cancel();
    }
}

#[tauri::command]
pub fn set_always_on_top(app: AppHandle, state: State<'_, AppState>, enabled: bool) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_always_on_top(enabled);
        let mut settings = state.settings.lock().unwrap();
        settings.always_on_top = enabled;
        settings.save();
    }
}

#[tauri::command]
pub fn is_running_as_admin() -> bool {
    #[cfg(target_os = "windows")]
    {
        unsafe { windows::Win32::UI::Shell::IsUserAnAdmin().as_bool() }
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

#[tauri::command]
pub fn restart_as_admin(_app: AppHandle) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        if let Ok(current_exe) = std::env::current_exe() {
            let exe_wide: Vec<u16> = current_exe
                .as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect();
            let op_wide: Vec<u16> = std::ffi::OsStr::new("runas")
                .encode_wide()
                .chain(Some(0))
                .collect();
            unsafe {
                let res = windows::Win32::UI::Shell::ShellExecuteW(
                    None,
                    windows::core::PCWSTR(op_wide.as_ptr()),
                    windows::core::PCWSTR(exe_wide.as_ptr()),
                    None,
                    None,
                    windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
                );
                if res.0 as usize > 32 {
                    std::process::exit(0);
                }
            }
        }
    }
}

#[tauri::command]
pub fn exit_app(app: AppHandle, state: State<'_, AppState>) {
    if let Some(token) = state.current_cancel_token.lock().unwrap().as_ref() {
        token.cancel();
    }
    app.exit(0);
}

#[tauri::command]
pub async fn get_update_state(
    state: State<'_, AppState>,
) -> Result<crate::updater::UpdateStatePayload, String> {
    Ok(state.updater.snapshot().await)
}

#[tauri::command]
pub async fn check_for_update(
    app: AppHandle,
) -> Result<crate::updater::UpdateStatePayload, String> {
    crate::updater::check_for_update_inner(&app, false).await
}

#[tauri::command]
pub async fn download_update(
    app: AppHandle,
) -> Result<crate::updater::UpdateStatePayload, String> {
    crate::updater::download_update_inner(&app).await
}

#[tauri::command]
pub async fn install_update(app: AppHandle) -> Result<(), String> {
    crate::updater::install_update_inner(&app).await
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn start_zip_batch(
    app: AppHandle,
    state: State<'_, AppState>,
    items: Vec<String>,
    destination: Option<String>,
    delete_original: bool,
    fast: bool,
    predict_ext: bool,
    keep_mtime: bool,
    single_zip_name: Option<String>,
) -> Result<(), String> {
    if items.is_empty() {
        return Ok(());
    }

    let cancel_token = std::sync::Arc::new(CancellationToken::new());
    *state.current_cancel_token.lock().unwrap() = Some(cancel_token.clone());

    let app_handle = app.clone();
    let dest_dir = destination.map(PathBuf::from);

    tokio::task::spawn_blocking(move || {
        let mut items = items;
        sort_paths_naturally(&mut items);

        let task_count = if single_zip_name.is_some() { 1 } else { items.len() };
        let (batch_workers, per_job_threads) = compute_concurrency_budget(fast, task_count);

        let options = ZipOptions {
            delete_original,
            predict_ext,
            keep_mtime,
            destination_dir: dest_dir,
            buffer_size: if fast { 4 * 1024 * 1024 } else { 2 * 1024 * 1024 },
            max_threads: Some(per_job_threads),
        };

        let (init_items, tasks): (Vec<QueueItemInit>, Vec<BatchTask>) =
            if let Some(custom_name) = single_zip_name {
                let scanned = parallel_scan_items(&items, fast, quick_scan_folder);
                let mut total_b = 0u64;
                let mut total_f = 0usize;
                for &(b, f) in &scanned {
                    total_b += b;
                    total_f += f;
                }
                let init = vec![QueueItemInit {
                    id: "single".to_string(),
                    name: format!("{}.zip", custom_name),
                    path: custom_name.clone(),
                    total_bytes: total_b,
                    total_files: total_f,
                }];
                let tasks = vec![BatchTask::Zip {
                    id: "single".to_string(),
                    sources: items.iter().map(PathBuf::from).collect(),
                    custom_name: Some(custom_name),
                    options,
                }];
                (init, tasks)
            } else {
                let scanned =
                    parallel_scan_items(&items, fast, |p| scan_zip_source(p, predict_ext));
                let init: Vec<QueueItemInit> = items
                    .iter()
                    .zip(scanned.iter())
                    .enumerate()
                    .map(|(i, (p, (b, f, _)))| {
                        let path = Path::new(p);
                        let name = path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_string();
                        QueueItemInit {
                            id: format!("item_{}", i),
                            name,
                            path: p.clone(),
                            total_bytes: *b,
                            total_files: *f,
                        }
                    })
                    .collect();

                let mut weighted: Vec<(u64, BatchTask)> = items
                    .into_iter()
                    .zip(scanned)
                    .enumerate()
                    .map(|(i, (p, (total_bytes, _, scan_opt)))| {
                        let id = format!("item_{}", i);
                        let src = PathBuf::from(p);
                        let task = match scan_opt {
                            Some(scan_result) => BatchTask::ZipWithScan {
                                id,
                                sources: vec![src],
                                scan_result,
                                custom_name: None,
                                options: options.clone(),
                            },
                            None => BatchTask::Zip {
                                id,
                                sources: vec![src],
                                custom_name: None,
                                options: options.clone(),
                            },
                        };
                        (total_bytes, task)
                    })
                    .collect();
                if fast && weighted.len() > 1 {
                    weighted.sort_by_key(|a| std::cmp::Reverse(a.0));
                }
                let tasks = weighted.into_iter().map(|(_, task)| task).collect();
                (init, tasks)
            };

        let mut grand_total_bytes = 0u64;
        let mut grand_total_files = 0usize;
        for it in &init_items {
            grand_total_bytes += it.total_bytes;
            grand_total_files += it.total_files;
        }

        let _ = app_handle.emit(
            "op-init",
            BatchInitPayload {
                is_zip: true,
                total_items: init_items.len(),
                grand_total_bytes,
                grand_total_files,
                items: init_items,
            },
        );

        let total_items = tasks.len();
        let coordinator = BatchCoordinator::new(batch_workers);
        let (progress_rx, result_rx) =
            coordinator.execute_batch(tasks, Some((*cancel_token).clone()));

        let completed_count = Arc::new(AtomicUsize::new(0));
        let completed_count_clone = completed_count.clone();

        let app_handle_progress = app_handle.clone();
        let progress_thread = std::thread::spawn(move || {
            run_progress_forwarder(
                |timeout| match timeout {
                    Some(d) => match progress_rx.recv_timeout(d) {
                        Ok(u) => Ok(u),
                        Err(e) if e.is_timeout() => Err(ProgressPollError::Timeout),
                        Err(_) => Err(ProgressPollError::Disconnected),
                    },
                    None => progress_rx.recv().map_err(|_| ProgressPollError::Disconnected),
                },
                &completed_count_clone,
                total_items,
                |payload| {
                    let _ = app_handle_progress.emit("op-progress", payload);
                },
            );
        });

        let mut total_bytes = 0u64;
        let mut total_files = 0usize;
        let mut items_succeeded = 0usize;
        let mut first_error = None;

        while let Ok((id, result)) = result_rx.recv() {
            match result {
                BatchTaskResult::Zip(Ok(res)) => {
                    total_bytes += res.bytes_written;
                    total_files += res.files_archived;
                    items_succeeded += 1;
                    completed_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let _ = app_handle.emit(
                        "item-completed",
                        ItemCompletedPayload {
                            id,
                            success: true,
                            bytes: res.bytes_written,
                            files: res.files_archived,
                            error: None,
                        },
                    );
                }
                BatchTaskResult::Zip(Err(e)) => {
                    if first_error.is_none() {
                        first_error = Some(e.to_string());
                    }
                    completed_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let _ = app_handle.emit(
                        "item-completed",
                        ItemCompletedPayload {
                            id,
                            success: false,
                            bytes: 0,
                            files: 0,
                            error: Some(e.to_string()),
                        },
                    );
                }
                _ => {}
            }
        }

        let _ = progress_thread.join();

        let cancelled = cancel_token.is_cancelled();
        let incomplete = items_succeeded < total_items;
        let success = first_error.is_none() && !cancelled && !incomplete;
        let error_message = first_error.or_else(|| {
            if cancelled || incomplete {
                Some("Operation cancelled".to_string())
            } else {
                None
            }
        });

        let _ = app_handle.emit(
            "op-completed",
            CompletedPayload {
                success,
                is_zip: true,
                total_bytes,
                total_files,
                items_completed: items_succeeded,
                total_items,
                error_message,
            },
        );
    });

    Ok(())
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn start_unzip_batch(
    app: AppHandle,
    state: State<'_, AppState>,
    items: Vec<String>,
    destination: Option<String>,
    delete_original: bool,
    fast: bool,
    keep_top_dir: bool,
    keep_mtime: bool,
) -> Result<(), String> {
    if items.is_empty() {
        return Ok(());
    }

    let cancel_token = std::sync::Arc::new(CancellationToken::new());
    *state.current_cancel_token.lock().unwrap() = Some(cancel_token.clone());

    let app_handle = app.clone();
    let dest_dir = destination.map(PathBuf::from);

    tokio::task::spawn_blocking(move || {
        let mut items = items;
        sort_paths_naturally(&mut items);

        let (batch_workers, per_job_threads) = compute_concurrency_budget(fast, items.len());

        let options = UnzipOptions {
            delete_original,
            keep_top_dir,
            destination_dir: dest_dir,
            keep_mtime,
            max_threads: Some(per_job_threads),
        };

        let scanned = parallel_scan_items(&items, fast, quick_scan_zip);

        let init_items: Vec<QueueItemInit> = items
            .iter()
            .zip(scanned.iter())
            .enumerate()
            .map(|(i, (p, &(b, f)))| {
                let path = Path::new(p);
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                QueueItemInit {
                    id: format!("item_{}", i),
                    name,
                    path: p.clone(),
                    total_bytes: b,
                    total_files: f,
                }
            })
            .collect();

        let mut grand_total_bytes = 0u64;
        let mut grand_total_files = 0usize;
        for it in &init_items {
            grand_total_bytes += it.total_bytes;
            grand_total_files += it.total_files;
        }

        let _ = app_handle.emit(
            "op-init",
            BatchInitPayload {
                is_zip: false,
                total_items: init_items.len(),
                grand_total_bytes,
                grand_total_files,
                items: init_items,
            },
        );

        let mut weighted: Vec<(u64, BatchTask)> = items
            .into_iter()
            .zip(scanned.iter())
            .enumerate()
            .map(|(i, (p, &(total_bytes, _)))| {
                (
                    total_bytes,
                    BatchTask::Unzip {
                        id: format!("item_{}", i),
                        archive_path: PathBuf::from(p),
                        options: options.clone(),
                    },
                )
            })
            .collect();
        if fast && weighted.len() > 1 {
            weighted.sort_by_key(|a| std::cmp::Reverse(a.0));
        }
        let tasks: Vec<BatchTask> = weighted.into_iter().map(|(_, task)| task).collect();

        let total_items = tasks.len();
        let coordinator = BatchCoordinator::new(batch_workers);
        let (progress_rx, result_rx) =
            coordinator.execute_batch(tasks, Some((*cancel_token).clone()));

        let completed_count = Arc::new(AtomicUsize::new(0));
        let completed_count_clone = completed_count.clone();

        let app_handle_progress = app_handle.clone();
        let progress_thread = std::thread::spawn(move || {
            run_progress_forwarder(
                |timeout| match timeout {
                    Some(d) => match progress_rx.recv_timeout(d) {
                        Ok(u) => Ok(u),
                        Err(e) if e.is_timeout() => Err(ProgressPollError::Timeout),
                        Err(_) => Err(ProgressPollError::Disconnected),
                    },
                    None => progress_rx.recv().map_err(|_| ProgressPollError::Disconnected),
                },
                &completed_count_clone,
                total_items,
                |payload| {
                    let _ = app_handle_progress.emit("op-progress", payload);
                },
            );
        });

        let mut total_bytes = 0u64;
        let mut total_files = 0usize;
        let mut items_succeeded = 0usize;
        let mut first_error = None;

        while let Ok((id, result)) = result_rx.recv() {
            match result {
                BatchTaskResult::Unzip(Ok(res)) => {
                    total_bytes += res.bytes_extracted;
                    total_files += res.files_extracted;
                    items_succeeded += 1;
                    completed_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let _ = app_handle.emit(
                        "item-completed",
                        ItemCompletedPayload {
                            id,
                            success: true,
                            bytes: res.bytes_extracted,
                            files: res.files_extracted,
                            error: None,
                        },
                    );
                }
                BatchTaskResult::Unzip(Err(e)) => {
                    if first_error.is_none() {
                        first_error = Some(e.to_string());
                    }
                    completed_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let _ = app_handle.emit(
                        "item-completed",
                        ItemCompletedPayload {
                            id,
                            success: false,
                            bytes: 0,
                            files: 0,
                            error: Some(e.to_string()),
                        },
                    );
                }
                _ => {}
            }
        }

        let _ = progress_thread.join();

        let cancelled = cancel_token.is_cancelled();
        let incomplete = items_succeeded < total_items;
        let success = first_error.is_none() && !cancelled && !incomplete;
        let error_message = first_error.or_else(|| {
            if cancelled || incomplete {
                Some("Operation cancelled".to_string())
            } else {
                None
            }
        });

        let _ = app_handle.emit(
            "op-completed",
            CompletedPayload {
                success,
                is_zip: false,
                total_bytes,
                total_files,
                items_completed: items_succeeded,
                total_items,
                error_message,
            },
        );
    });

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use archive_helper_core::progress::ProgressUpdate;
    use std::sync::mpsc;

    #[test]
    fn test_compute_concurrency_budget() {
        assert_eq!(compute_concurrency_budget(false, 10), (1, 1));
        assert_eq!(compute_concurrency_budget(false, 1), (1, 1));

        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let (bw_single, jt_single) = compute_concurrency_budget(true, 1);
        assert_eq!(bw_single, 1);
        assert_eq!(jt_single, cores.max(1));

        let (bw_many, jt_many) = compute_concurrency_budget(true, 10);
        assert_eq!(bw_many, cores.clamp(1, 3));
        assert_eq!(jt_many, (cores / bw_many).max(1));
    }

    #[test]
    fn test_parallel_scan_items_preserves_order() {
        let items: Vec<String> = (0..12).map(|i| format!("item_{:02}", i)).collect();
        let seq = parallel_scan_items(&items, false, |p| {
            let s = p.to_string_lossy();
            let idx: u64 = s.strip_prefix("item_").unwrap().parse().unwrap();
            (idx * 100, idx as usize + 1)
        });
        let par = parallel_scan_items(&items, true, |p| {
            let s = p.to_string_lossy();
            let idx: u64 = s.strip_prefix("item_").unwrap().parse().unwrap();
            (idx * 100, idx as usize + 1)
        });
        assert_eq!(seq, par);
        assert_eq!(par[0], (0, 1));
        assert_eq!(par[11], (1100, 12));
    }

    #[test]
    fn test_run_progress_forwarder_coalesces_and_flushes() {
        let (tx, rx) = mpsc::channel::<ProgressUpdate>();
        let completed = AtomicUsize::new(1);

        let make_update = |id: &str, bytes: u64, files: usize| ProgressUpdate {
            operation_id: id.to_string(),
            item_name: format!("{}.zip", id),
            stage: OperationStage::Archiving,
            bytes_processed: bytes,
            total_bytes: 1000,
            files_processed: files,
            total_files: 10,
            current_file: Some("f.bin".to_string()),
            bytes_per_sec: 1234.0,
        };

        // First update emits immediately; subsequent rapid updates for same id coalesce
        // and must flush when the channel disconnects.
        tx.send(make_update("item_0", 100, 1)).unwrap();
        tx.send(make_update("item_0", 200, 2)).unwrap();
        tx.send(make_update("item_0", 500, 5)).unwrap();
        tx.send(make_update("item_1", 300, 3)).unwrap();
        tx.send(make_update("item_1", 700, 7)).unwrap();
        drop(tx);

        let mut emitted = Vec::new();
        run_progress_forwarder(
            |timeout| match timeout {
                Some(d) => match rx.recv_timeout(d) {
                    Ok(u) => Ok(u),
                    Err(mpsc::RecvTimeoutError::Timeout) => Err(ProgressPollError::Timeout),
                    Err(mpsc::RecvTimeoutError::Disconnected) => Err(ProgressPollError::Disconnected),
                },
                None => rx.recv().map_err(|_| ProgressPollError::Disconnected),
            },
            &completed,
            4,
            |payload| emitted.push(payload),
        );

        let item0_updates: Vec<_> = emitted.iter().filter(|p| p.id == "item_0").collect();
        let item1_updates: Vec<_> = emitted.iter().filter(|p| p.id == "item_1").collect();

        assert!(!item0_updates.is_empty());
        assert_eq!(item0_updates.last().unwrap().bytes_processed, 500);
        assert_eq!(item0_updates.last().unwrap().files_processed, 5);
        assert_eq!(item0_updates.last().unwrap().item_index, 1);
        assert_eq!(item0_updates.last().unwrap().total_items, 4);

        assert!(!item1_updates.is_empty());
        assert_eq!(item1_updates.last().unwrap().bytes_processed, 700);
        assert_eq!(item1_updates.last().unwrap().files_processed, 7);
        assert!(emitted.len() <= 3, "expected coalescing, got {} emits", emitted.len());
    }
}
