use archive_helper_core::batch::{BatchCoordinator, BatchTask, BatchTaskResult};
use archive_helper_core::extract::UnzipOptions;
use archive_helper_core::fs::validate_archive_name as core_validate_archive_name;
use archive_helper_core::progress::{CancellationToken, OperationStage, ProgressUpdate};
use archive_helper_core::scanner::{compute_selection_root, PreScanResult};
use archive_helper_core::zip::ZipOptions;
use archive_helper_core::ArchiveError;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::updater::UpdateStatePayload;

#[derive(Debug, Clone)]
pub struct QueueItemInit {
    pub id: String,
    pub name: String,
    pub total_bytes: u64,
    pub total_files: usize,
}

#[derive(Debug, Clone)]
pub struct BatchInitPayload {
    pub is_zip: bool,
    pub total_items: usize,
    pub grand_total_bytes: u64,
    pub grand_total_files: usize,
    pub items: Vec<QueueItemInit>,
}

#[derive(Debug, Clone)]
pub struct ItemCompletedPayload {
    pub id: String,
    pub success: bool,
    pub cancelled: bool,
    pub bytes: u64,
    pub files: usize,
}

#[derive(Debug, Clone)]
pub struct ProgressPayload {
    pub id: String,
    pub bytes_processed: u64,
    pub total_bytes: u64,
    pub files_processed: usize,
    pub total_files: usize,
    pub current_item_name: Option<String>,
    pub item_index: usize,
}

#[derive(Debug, Clone)]
pub struct CompletedPayload {
    pub success: bool,
    pub cancelled: bool,
    pub is_zip: bool,
    pub total_bytes: u64,
    pub total_files: usize,
    pub items_completed: usize,
    pub total_items: usize,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PasswordNeededPayload {
    pub paths: Vec<String>,
    pub wrong_password: bool,
}

#[derive(Debug, Clone)]
pub enum AppEvent {
    OpInit(BatchInitPayload),
    OpProgress(ProgressPayload),
    ItemCompleted(ItemCompletedPayload),
    PasswordNeeded(PasswordNeededPayload),
    OpCompleted(CompletedPayload),
    UpdateState(UpdateStatePayload),
    FolderPicked { is_zip: bool, path: Option<String> },
    DragEnter { paths: Vec<String>, x: f32, y: f32 },
    DragOver { x: f32, y: f32 },
    DragLeave,
    DragDrop { paths: Vec<String>, x: f32, y: f32 },
}

pub type EventSink = Arc<dyn Fn(AppEvent) + Send + Sync>;

pub fn make_event_sink(tx: Sender<AppEvent>, hwnd_raw: isize, msg_id: u32) -> EventSink {
    Arc::new(move |ev| {
        let _ = tx.send(ev);
        unsafe {
            let hwnd = windows::Win32::Foundation::HWND(hwnd_raw as *mut _);
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                Some(hwnd),
                msg_id,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            );
        }
    })
}

pub fn get_default_zip_name(paths: &[String]) -> String {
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

pub fn validate_archive_name(name: &str) -> bool {
    core_validate_archive_name(name).is_ok()
}

fn quick_scan_zip(path: &Path) -> (u64, usize) {
    archive_helper_core::inspect_archive(path).unwrap_or((0, 0))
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

pub(crate) fn scan_zip_source(path: &Path, predict_ext: bool) -> (u64, usize, Option<PreScanResult>) {
    match archive_helper_core::scan_sources(&[path.to_path_buf()], predict_ext) {
        Ok(res) => (res.total_bytes, res.total_files, Some(res)),
        Err(_) => (0, 0, None),
    }
}

pub(crate) fn parallel_scan_items<T, F>(items: &[String], fast: bool, scan_fn: F) -> Vec<T>
where
    T: Send + Clone + Default,
    F: Fn(&Path) -> T + Sync,
{
    parallel_scan_items_cancellable(items, fast, None, scan_fn)
}

pub(crate) fn parallel_scan_items_cancellable<T, F>(
    items: &[String],
    fast: bool,
    cancel_token: Option<&CancellationToken>,
    scan_fn: F,
) -> Vec<T>
where
    T: Send + Clone + Default,
    F: Fn(&Path) -> T + Sync,
{
    if !fast || items.len() <= 1 {
        let mut results = vec![T::default(); items.len()];
        for (idx, p) in items.iter().enumerate() {
            if cancel_token.is_some_and(|t| t.check_cancelled().is_err()) {
                break;
            }
            results[idx] = scan_fn(Path::new(p));
        }
        return results;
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
                    if cancel_token.is_some_and(|t| t.check_cancelled().is_err()) {
                        break;
                    }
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

#[cfg(test)]
pub(crate) fn compute_concurrency_budget(fast: bool, task_count: usize) -> (usize, usize) {
    archive_helper_core::recommended_batch_concurrency(fast, task_count)
}

pub(crate) fn compute_concurrency_budget_for_op(
    fast: bool,
    task_count: usize,
    is_unzip: bool,
    sample_path: Option<&Path>,
) -> (usize, usize) {
    archive_helper_core::recommended_batch_concurrency_for_op(fast, task_count, is_unzip, sample_path)
}

const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(40);

enum ProgressPollError {
    Timeout,
    Disconnected,
}

fn build_progress_payload(progress: ProgressUpdate, item_index: usize) -> ProgressPayload {
    let _ = OperationStage::Scanning;
    ProgressPayload {
        id: progress.operation_id,
        bytes_processed: progress.bytes_processed,
        total_bytes: progress.total_bytes,
        files_processed: progress.files_processed,
        total_files: progress.total_files,
        current_item_name: Some(progress.item_name),
        item_index,
    }
}

fn flush_pending_progress<F>(
    pending: &mut HashMap<String, ProgressUpdate>,
    completed_count: &AtomicUsize,
    emit_fn: &mut F,
) where
    F: FnMut(ProgressPayload),
{
    if pending.is_empty() {
        return;
    }
    let item_index = completed_count.load(Ordering::Relaxed);
    for (_, progress) in pending.drain() {
        emit_fn(build_progress_payload(progress, item_index));
    }
}

fn run_progress_forwarder<R, E>(
    mut recv_next: R,
    completed_count: &AtomicUsize,
    mut emit_fn: E,
) where
    R: FnMut(Option<Duration>) -> Result<ProgressUpdate, ProgressPollError>,
    E: FnMut(ProgressPayload),
{
    let mut pending: HashMap<String, ProgressUpdate> = HashMap::new();
    let mut last_emit = Instant::now() - PROGRESS_EMIT_INTERVAL;

    loop {
        if pending.is_empty() {
            match recv_next(None) {
                Ok(update) => {
                    if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
                        let item_index = completed_count.load(Ordering::Relaxed);
                        emit_fn(build_progress_payload(update, item_index));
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
                flush_pending_progress(&mut pending, completed_count, &mut emit_fn);
                last_emit = Instant::now();
                break;
            }
            let remaining = PROGRESS_EMIT_INTERVAL - elapsed;
            match recv_next(Some(remaining)) {
                Ok(update) => {
                    pending.insert(update.operation_id.clone(), update);
                }
                Err(ProgressPollError::Timeout) => {
                    flush_pending_progress(&mut pending, completed_count, &mut emit_fn);
                    last_emit = Instant::now();
                    break;
                }
                Err(ProgressPollError::Disconnected) => {
                    flush_pending_progress(&mut pending, completed_count, &mut emit_fn);
                    return;
                }
            }
        }
    }

    flush_pending_progress(&mut pending, completed_count, &mut emit_fn);
}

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

pub(crate) fn sort_paths_naturally(items: &mut [String]) {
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

#[allow(clippy::too_many_arguments)]
pub fn start_zip_batch(
    sink: EventSink,
    cancel_token: Arc<CancellationToken>,
    items: Vec<String>,
    destination: Option<String>,
    delete_original: bool,
    fast: bool,
    predict_ext: bool,
    keep_mtime: bool,
    single_zip_name: Option<String>,
) {
    if items.is_empty() {
        return;
    }

    let dest_dir = destination.map(PathBuf::from);
    std::thread::spawn(move || {
        let mut items = items;
        sort_paths_naturally(&mut items);

        let task_count = if single_zip_name.is_some() { 1 } else { items.len() };
        let sample_path = dest_dir
            .as_deref()
            .or_else(|| items.first().map(Path::new));
        let (batch_workers, per_job_threads) =
            compute_concurrency_budget_for_op(fast, task_count, false, sample_path);

        let options = ZipOptions {
            delete_original,
            predict_ext,
            keep_mtime,
            destination_dir: dest_dir,
            buffer_size: if fast { 4 * 1024 * 1024 } else { 2 * 1024 * 1024 },
            max_threads: Some(per_job_threads),
        };

        let (init_items, id_to_label, tasks): (
            Vec<QueueItemInit>,
            HashMap<String, String>,
            Vec<BatchTask>,
        ) = if let Some(custom_name) = single_zip_name {
                let scanned =
                    parallel_scan_items_cancellable(&items, fast, Some(&cancel_token), quick_scan_folder);
                if cancel_token.is_cancelled() {
                    sink(AppEvent::OpCompleted(CompletedPayload {
                        success: false,
                        cancelled: true,
                        is_zip: true,
                        total_bytes: 0,
                        total_files: 0,
                        items_completed: 0,
                        total_items: 1,
                        error_message: Some("Operation cancelled".to_string()),
                    }));
                    return;
                }
                let mut total_b = 0u64;
                let mut total_f = 0usize;
                for &(b, f) in &scanned {
                    total_b += b;
                    total_f += f;
                }
                let label = if items.len() == 1 {
                    format!("{}.zip ({})", custom_name, items[0])
                } else {
                    format!("{}.zip ({} sources)", custom_name, items.len())
                };
                let mut labels = HashMap::with_capacity(1);
                labels.insert("single".to_string(), label);
                let init = vec![QueueItemInit {
                    id: "single".to_string(),
                    name: format!("{}.zip", custom_name),
                    total_bytes: total_b,
                    total_files: total_f,
                }];
                let tasks = vec![BatchTask::Zip {
                    id: "single".to_string(),
                    sources: items.iter().map(PathBuf::from).collect(),
                    custom_name: Some(custom_name),
                    options,
                }];
                (init, labels, tasks)
            } else {
                let total_count = items.len();
                let scanned = parallel_scan_items_cancellable(
                    &items,
                    fast,
                    Some(&cancel_token),
                    |p| scan_zip_source(p, predict_ext),
                );
                if cancel_token.is_cancelled() {
                    sink(AppEvent::OpCompleted(CompletedPayload {
                        success: false,
                        cancelled: true,
                        is_zip: true,
                        total_bytes: 0,
                        total_files: 0,
                        items_completed: 0,
                        total_items: total_count,
                        error_message: Some("Operation cancelled".to_string()),
                    }));
                    return;
                }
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
                            total_bytes: *b,
                            total_files: *f,
                        }
                    })
                    .collect();

                let labels: HashMap<String, String> = items
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (format!("item_{}", i), p.clone()))
                    .collect();

                let tasks: Vec<BatchTask> = items
                    .into_iter()
                    .zip(scanned)
                    .enumerate()
                    .map(|(i, (p, (_, _, scan_opt)))| {
                        let id = format!("item_{}", i);
                        let src = PathBuf::from(p);
                        match scan_opt {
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
                        }
                    })
                    .collect();
                (init, labels, tasks)
            };

        let mut grand_total_bytes = 0u64;
        let mut grand_total_files = 0usize;
        for it in &init_items {
            grand_total_bytes += it.total_bytes;
            grand_total_files += it.total_files;
        }

        sink(AppEvent::OpInit(BatchInitPayload {
            is_zip: true,
            total_items: init_items.len(),
            grand_total_bytes,
            grand_total_files,
            items: init_items,
        }));

        let total_items = tasks.len();
        let coordinator = BatchCoordinator::new(batch_workers);
        let (progress_rx, result_rx) =
            coordinator.execute_batch(tasks, Some((*cancel_token).clone()));

        let completed_count = Arc::new(AtomicUsize::new(0));
        let completed_count_clone = completed_count.clone();
        let sink_progress = sink.clone();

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
                |payload| sink_progress(AppEvent::OpProgress(payload)),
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
                    completed_count.fetch_add(1, Ordering::Relaxed);
                    sink(AppEvent::ItemCompleted(ItemCompletedPayload {
                        id,
                        success: true,
                        cancelled: false,
                        bytes: res.bytes_written,
                        files: res.files_archived,
                    }));
                }
                BatchTaskResult::Zip(Err(ArchiveError::Cancelled)) => {
                    completed_count.fetch_add(1, Ordering::Relaxed);
                    sink(AppEvent::ItemCompleted(ItemCompletedPayload {
                        id,
                        success: false,
                        cancelled: true,
                        bytes: 0,
                        files: 0,
                    }));
                }
                BatchTaskResult::Zip(Err(e)) => {
                    let msg = match id_to_label.get(&id) {
                        Some(label) => format!("{label}: {e}"),
                        None => format!("{id}: {e}"),
                    };
                    crate::error_log::append_entry("zip", &msg);
                    if first_error.is_none() {
                        first_error = Some(e.to_string());
                    }
                    completed_count.fetch_add(1, Ordering::Relaxed);
                    sink(AppEvent::ItemCompleted(ItemCompletedPayload {
                        id,
                        success: false,
                        cancelled: false,
                        bytes: 0,
                        files: 0,
                    }));
                }
                _ => {}
            }
        }

        let _ = progress_thread.join();

        let cancelled = cancel_token.is_cancelled();
        let incomplete = items_succeeded < total_items;
        let success = first_error.is_none() && !cancelled && !incomplete;
        let error_message = if cancelled {
            Some("Operation cancelled".to_string())
        } else {
            first_error.or_else(|| {
                if incomplete {
                    Some("Operation cancelled".to_string())
                } else {
                    None
                }
            })
        };

        sink(AppEvent::OpCompleted(CompletedPayload {
            success,
            cancelled,
            is_zip: true,
            total_bytes,
            total_files,
            items_completed: items_succeeded,
            total_items,
            error_message,
        }));
    });
}

#[allow(clippy::too_many_arguments)]
pub fn start_unzip_batch(
    sink: EventSink,
    cancel_token: Arc<CancellationToken>,
    items: Vec<String>,
    destination: Option<String>,
    delete_original: bool,
    fast: bool,
    keep_top_dir: bool,
    keep_mtime: bool,
    password: Option<String>,
    save_password_on_success: bool,
) {
    if items.is_empty() {
        return;
    }

    let dest_dir = destination.map(PathBuf::from);
    std::thread::spawn(move || {
        let deduped = archive_helper_core::deduplicate_archive_paths(
            &items.iter().map(PathBuf::from).collect::<Vec<_>>(),
        );
        let mut items: Vec<String> = deduped
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        sort_paths_naturally(&mut items);

        let sample_path = dest_dir
            .as_deref()
            .or_else(|| items.first().map(Path::new));
        let (batch_workers, per_job_threads) =
            compute_concurrency_budget_for_op(fast, items.len(), true, sample_path);

        let is_manual_pw = password.is_some();
        let manual_pw = password.clone();
        let options = UnzipOptions {
            delete_original,
            keep_top_dir,
            destination_dir: dest_dir,
            keep_mtime,
            max_threads: Some(per_job_threads),
            password,
        };

        let total_count = items.len();
        let scanned =
            parallel_scan_items_cancellable(&items, fast, Some(&cancel_token), quick_scan_zip);
        if cancel_token.is_cancelled() {
            sink(AppEvent::OpCompleted(CompletedPayload {
                success: false,
                cancelled: true,
                is_zip: false,
                total_bytes: 0,
                total_files: 0,
                items_completed: 0,
                total_items: total_count,
                error_message: Some("Operation cancelled".to_string()),
            }));
            return;
        }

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

        sink(AppEvent::OpInit(BatchInitPayload {
            is_zip: false,
            total_items: init_items.len(),
            grand_total_bytes,
            grand_total_files,
            items: init_items,
        }));

        let id_to_path: HashMap<String, String> = items
            .iter()
            .enumerate()
            .map(|(i, p)| (format!("item_{}", i), p.clone()))
            .collect();

        let tasks: Vec<BatchTask> = items
            .into_iter()
            .enumerate()
            .map(|(i, p)| BatchTask::Unzip {
                id: format!("item_{}", i),
                archive_path: PathBuf::from(p),
                options: options.clone(),
            })
            .collect();

        let total_items = tasks.len();
        let coordinator = BatchCoordinator::new(batch_workers);
        let (progress_rx, result_rx) =
            coordinator.execute_batch(tasks, Some((*cancel_token).clone()));

        let completed_count = Arc::new(AtomicUsize::new(0));
        let completed_count_clone = completed_count.clone();
        let sink_progress = sink.clone();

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
                |payload| sink_progress(AppEvent::OpProgress(payload)),
            );
        });

        let mut total_bytes = 0u64;
        let mut total_files = 0usize;
        let mut items_succeeded = 0usize;
        let mut first_error = None;
        let mut pw_failed: Vec<(String, String)> = Vec::new();

        while let Ok((id, result)) = result_rx.recv() {
            match result {
                BatchTaskResult::Unzip(Ok(res)) => {
                    total_bytes += res.bytes_extracted;
                    total_files += res.files_extracted;
                    items_succeeded += 1;
                    completed_count.fetch_add(1, Ordering::Relaxed);
                    sink(AppEvent::ItemCompleted(ItemCompletedPayload {
                        id,
                        success: true,
                        cancelled: false,
                        bytes: res.bytes_extracted,
                        files: res.files_extracted,
                    }));
                }
                BatchTaskResult::Unzip(Err(
                    ArchiveError::PasswordRequired | ArchiveError::WrongPassword,
                )) => {
                    if let Some(p) = id_to_path.get(&id).cloned() {
                        pw_failed.push((id, p));
                    } else {
                        completed_count.fetch_add(1, Ordering::Relaxed);
                        sink(AppEvent::ItemCompleted(ItemCompletedPayload {
                            id,
                            success: false,
                            cancelled: false,
                            bytes: 0,
                            files: 0,
                        }));
                    }
                }
                BatchTaskResult::Unzip(Err(ArchiveError::Cancelled)) => {
                    completed_count.fetch_add(1, Ordering::Relaxed);
                    sink(AppEvent::ItemCompleted(ItemCompletedPayload {
                        id,
                        success: false,
                        cancelled: true,
                        bytes: 0,
                        files: 0,
                    }));
                }
                BatchTaskResult::Unzip(Err(e)) => {
                    let msg = match id_to_path.get(&id) {
                        Some(path) => format!("{path}: {e}"),
                        None => format!("{id}: {e}"),
                    };
                    crate::error_log::append_entry("unzip", &msg);
                    if first_error.is_none() {
                        first_error = Some(e.to_string());
                    }
                    completed_count.fetch_add(1, Ordering::Relaxed);
                    sink(AppEvent::ItemCompleted(ItemCompletedPayload {
                        id,
                        success: false,
                        cancelled: false,
                        bytes: 0,
                        files: 0,
                    }));
                }
                _ => {}
            }
        }

        let _ = progress_thread.join();

        let mut still_locked_paths: Vec<String> = Vec::new();
        if !cancel_token.is_cancelled() && !pw_failed.is_empty() {
            if is_manual_pw {
                still_locked_paths.extend(pw_failed.into_iter().map(|(_, p)| p));
            } else {
                let saved = crate::passwords::load();
                let mut last_working: Option<String> = None;
                for (id, path_str) in pw_failed {
                    if cancel_token.check_cancelled().is_err() {
                        break;
                    }
                    let mut candidates: Vec<String> = Vec::with_capacity(saved.len() + 1);
                    if let Some(ref w) = last_working {
                        candidates.push(w.clone());
                    }
                    for s in &saved {
                        if last_working.as_deref() != Some(s.as_str()) {
                            candidates.push(s.clone());
                        }
                    }

                    let mut outcome = Err(ArchiveError::PasswordRequired);
                    for cand in candidates {
                        if cancel_token.check_cancelled().is_err() {
                            outcome = Err(ArchiveError::Cancelled);
                            break;
                        }
                        let mut attempt_opts = options.clone();
                        attempt_opts.password = Some(cand.clone());
                        let coord = BatchCoordinator::new(1);
                        let task = BatchTask::Unzip {
                            id: id.clone(),
                            archive_path: PathBuf::from(&path_str),
                            options: attempt_opts,
                        };
                        let (prx, rrx) = coord.execute_batch(vec![task], Some((*cancel_token).clone()));
                        let cc = completed_count.clone();
                        let sp = sink.clone();
                        let fwd = std::thread::spawn(move || {
                            run_progress_forwarder(
                                |timeout| match timeout {
                                    Some(d) => match prx.recv_timeout(d) {
                                        Ok(u) => Ok(u),
                                        Err(e) if e.is_timeout() => Err(ProgressPollError::Timeout),
                                        Err(_) => Err(ProgressPollError::Disconnected),
                                    },
                                    None => prx.recv().map_err(|_| ProgressPollError::Disconnected),
                                },
                                &cc,
                                |payload| sp(AppEvent::OpProgress(payload)),
                            );
                        });
                        let res = match rrx.recv() {
                            Ok((_, BatchTaskResult::Unzip(r))) => r,
                            _ => Err(ArchiveError::Cancelled),
                        };
                        let _ = fwd.join();
                        match res {
                            Ok(ok) => {
                                crate::passwords::promote_if_present(&cand);
                                last_working = Some(cand);
                                outcome = Ok(ok);
                                break;
                            }
                            Err(ArchiveError::PasswordRequired | ArchiveError::WrongPassword) => {
                                continue;
                            }
                            Err(e) => {
                                outcome = Err(e);
                                break;
                            }
                        }
                    }

                    match outcome {
                        Ok(res) => {
                            total_bytes += res.bytes_extracted;
                            total_files += res.files_extracted;
                            items_succeeded += 1;
                            completed_count.fetch_add(1, Ordering::Relaxed);
                            sink(AppEvent::ItemCompleted(ItemCompletedPayload {
                                id,
                                success: true,
                                cancelled: false,
                                bytes: res.bytes_extracted,
                                files: res.files_extracted,
                            }));
                        }
                        Err(ArchiveError::PasswordRequired | ArchiveError::WrongPassword) => {
                            still_locked_paths.push(path_str);
                        }
                        Err(ArchiveError::Cancelled) => {
                            completed_count.fetch_add(1, Ordering::Relaxed);
                            sink(AppEvent::ItemCompleted(ItemCompletedPayload {
                                id,
                                success: false,
                                cancelled: true,
                                bytes: 0,
                                files: 0,
                            }));
                        }
                        Err(e) => {
                            crate::error_log::append_entry("unzip", &format!("{path_str}: {e}"));
                            if first_error.is_none() {
                                first_error = Some(e.to_string());
                            }
                            completed_count.fetch_add(1, Ordering::Relaxed);
                            sink(AppEvent::ItemCompleted(ItemCompletedPayload {
                                id,
                                success: false,
                                cancelled: false,
                                bytes: 0,
                                files: 0,
                            }));
                        }
                    }
                }
            }
        }

        if save_password_on_success && items_succeeded > 0 {
            if let Some(ref pw) = manual_pw {
                crate::passwords::save_password(pw);
            }
        }

        if !cancel_token.is_cancelled() && !still_locked_paths.is_empty() {
            sink(AppEvent::PasswordNeeded(PasswordNeededPayload {
                paths: still_locked_paths,
                wrong_password: is_manual_pw && items_succeeded == 0,
            }));
            return;
        }

        let cancelled = cancel_token.is_cancelled();
        let incomplete = items_succeeded < total_items;
        let success = first_error.is_none() && !cancelled && !incomplete;
        let error_message = if cancelled {
            Some("Operation cancelled".to_string())
        } else {
            first_error.or_else(|| {
                if incomplete {
                    Some("Operation cancelled".to_string())
                } else {
                    None
                }
            })
        };

        sink(AppEvent::OpCompleted(CompletedPayload {
            success,
            cancelled,
            is_zip: false,
            total_bytes,
            total_files,
            items_completed: items_succeeded,
            total_items,
            error_message,
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert_eq!(jt_single, cores.clamp(1, 8));

        let (bw_many, jt_many) = compute_concurrency_budget(true, 10);
        assert_eq!(bw_many, cores.clamp(1, 2));
        assert_eq!(jt_many, (cores / bw_many).clamp(1, 2));

        let (uw, ut) = compute_concurrency_budget_for_op(true, 10, true, None);
        assert_eq!(uw, 1);
        assert_eq!(ut, cores.clamp(1, 4));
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
            |payload| emitted.push(payload),
        );

        let item0_updates: Vec<_> = emitted.iter().filter(|p| p.id == "item_0").collect();
        let item1_updates: Vec<_> = emitted.iter().filter(|p| p.id == "item_1").collect();

        assert!(!item0_updates.is_empty());
        assert_eq!(item0_updates.last().unwrap().bytes_processed, 500);
        assert_eq!(item0_updates.last().unwrap().files_processed, 5);
        assert_eq!(item0_updates.last().unwrap().item_index, 1);

        assert!(!item1_updates.is_empty());
        assert_eq!(item1_updates.last().unwrap().bytes_processed, 700);
        assert_eq!(item1_updates.last().unwrap().files_processed, 7);
        assert!(emitted.len() <= 3, "expected coalescing, got {} emits", emitted.len());
    }
}
