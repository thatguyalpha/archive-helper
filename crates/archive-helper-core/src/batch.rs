use crate::error::ArchiveError;
use crate::extract::{extract_archive_with_resources, ExtractResult, UnzipOptions};
use crate::progress::{CancellationToken, ProgressUpdate};
use crate::scanner::{scan_sources, PreScanResult};
use crate::zip::{create_archive_from_scan_with_pool, ArchiveResult, BufferPool, ZipOptions};
use crossbeam_channel::Receiver;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// A task to be executed within a batch operation.
#[derive(Debug, Clone)]
pub enum BatchTask {
    Zip {
        id: String,
        sources: Vec<PathBuf>,
        custom_name: Option<String>,
        options: ZipOptions,
    },
    ZipWithScan {
        id: String,
        sources: Vec<PathBuf>,
        scan_result: PreScanResult,
        custom_name: Option<String>,
        options: ZipOptions,
    },
    Unzip {
        id: String,
        archive_path: PathBuf,
        options: UnzipOptions,
    },
}

impl BatchTask {
    pub fn id(&self) -> &str {
        match self {
            BatchTask::Zip { id, .. }
            | BatchTask::ZipWithScan { id, .. }
            | BatchTask::Unzip { id, .. } => id,
        }
    }
}

/// Storage media classification used to tune concurrency without oversubscribing disks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageClass {
    Nvme,
    SataSsd,
    Hdd,
    UsbHdd,
    Unknown,
}

/// Detects the backing storage class for `path` (cached per drive letter on Windows).
pub fn detect_storage_class(path: &Path) -> StorageClass {
    #[cfg(windows)]
    {
        use std::collections::HashMap;
        use std::sync::OnceLock;

        let norm = crate::fs::normalize_extended_path(path);
        let bytes = norm.as_os_str().as_encoded_bytes();
        // Expect \\?\X:\...
        if bytes.len() < 6 || !bytes.starts_with(br"\\?\") || bytes[5] != b':' {
            return StorageClass::Unknown;
        }
        let drive = bytes[4].to_ascii_uppercase();
        if !drive.is_ascii_alphabetic() {
            return StorageClass::Unknown;
        }

        static CACHE: OnceLock<Mutex<HashMap<u8, StorageClass>>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(&class) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&drive) {
            return class;
        }

        let class = query_drive_storage_class_win32(drive);
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(drive, class);
        class
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        StorageClass::Unknown
    }
}

#[cfg(windows)]
fn query_drive_storage_class_win32(drive_ascii_upper: u8) -> StorageClass {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    #[repr(C)]
    struct StoragePropertyQuery {
        property_id: u32,
        query_type: u32,
        additional_parameters: [u8; 1],
    }

    #[repr(C)]
    struct DeviceSeekPenaltyDescriptor {
        version: u32,
        size: u32,
        incurs_seek_penalty: u8,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            h_device: HANDLE,
            dw_io_control_code: u32,
            lp_in_buffer: *const c_void,
            n_in_buffer_size: u32,
            lp_out_buffer: *mut c_void,
            n_out_buffer_size: u32,
            lp_bytes_returned: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
    }

    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    const STORAGE_DEVICE_PROPERTY: u32 = 0;
    const STORAGE_DEVICE_SEEK_PENALTY_PROPERTY: u32 = 7;
    const PROPERTY_STANDARD_QUERY: u32 = 0;
    const BUS_TYPE_USB: u32 = 7;
    const BUS_TYPE_NVME: u32 = 17;

    let vol_wide: [u16; 7] = [
        b'\\' as u16,
        b'\\' as u16,
        b'.' as u16,
        b'\\' as u16,
        drive_ascii_upper as u16,
        b':' as u16,
        0,
    ];

    let handle = unsafe {
        CreateFileW(
            vol_wide.as_ptr(),
            0, // metadata-only query; works without Administrator rights
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return StorageClass::Unknown;
    }

    let mut bus_type = 0u32;
    let mut returned = 0u32;
    let mut dev_buf = [0u8; 256];
    let dev_query = StoragePropertyQuery {
        property_id: STORAGE_DEVICE_PROPERTY,
        query_type: PROPERTY_STANDARD_QUERY,
        additional_parameters: [0],
    };
    let dev_ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const dev_query).cast(),
            std::mem::size_of::<StoragePropertyQuery>() as u32,
            dev_buf.as_mut_ptr().cast(),
            dev_buf.len() as u32,
            &raw mut returned,
            std::ptr::null_mut(),
        )
    };
    // STORAGE_DEVICE_DESCRIPTOR.BusType is at byte offset 28 (4 bytes, STORAGE_BUS_TYPE enum).
    if dev_ok != 0 && returned >= 32 {
        bus_type = u32::from_le_bytes([dev_buf[28], dev_buf[29], dev_buf[30], dev_buf[31]]);
    }

    let mut seek_penalty: Option<bool> = None;
    let seek_query = StoragePropertyQuery {
        property_id: STORAGE_DEVICE_SEEK_PENALTY_PROPERTY,
        query_type: PROPERTY_STANDARD_QUERY,
        additional_parameters: [0],
    };
    let mut seek_desc = DeviceSeekPenaltyDescriptor {
        version: 0,
        size: 0,
        incurs_seek_penalty: 0,
    };
    let seek_ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const seek_query).cast(),
            std::mem::size_of::<StoragePropertyQuery>() as u32,
            (&raw mut seek_desc).cast(),
            std::mem::size_of::<DeviceSeekPenaltyDescriptor>() as u32,
            &raw mut returned,
            std::ptr::null_mut(),
        )
    };
    if seek_ok != 0 && returned >= std::mem::size_of::<DeviceSeekPenaltyDescriptor>() as u32 {
        seek_penalty = Some(seek_desc.incurs_seek_penalty != 0);
    }

    unsafe {
        CloseHandle(handle);
    }

    match (seek_penalty, bus_type) {
        (Some(true), BUS_TYPE_USB) => StorageClass::UsbHdd,
        (Some(true), _) => StorageClass::Hdd,
        (Some(false), BUS_TYPE_NVME) => StorageClass::Nvme,
        (Some(false), _) => StorageClass::SataSsd,
        (None, BUS_TYPE_NVME) => StorageClass::Nvme,
        (None, BUS_TYPE_USB) => StorageClass::UsbHdd,
        (None, _) => StorageClass::Unknown,
    }
}

/// Computes recommended `(batch_workers, per_job_threads)` for a batch of `task_count` items.
///
/// Tuned from empirical sweeps across NVMe, SATA SSD, HDD, and USB HDD:
/// `2x2` (4 total threads) beats `3x5` (15 threads) across SSDs by avoiding I/O contention.
pub fn recommended_batch_concurrency(fast: bool, task_count: usize) -> (usize, usize) {
    if !fast {
        return (1, 1);
    }

    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .max(1);

    if task_count <= 1 {
        return (1, cores.min(8));
    }

    let batch_workers = cores.min(2).min(task_count).max(1);
    let per_job_threads = (cores / batch_workers).clamp(1, 2);
    (batch_workers, per_job_threads)
}

/// Computes operation- and storage-aware `(batch_workers, per_job_threads)`:
/// - Unzip uses `1x4` (strictly top-to-bottom single sequential reader + up to 4 parallel writers),
///   which beat `2x2`, `2x4`, and `3x5` on both NVMe and SATA SSD.
/// - Zip uses `2x2` on SSD/NVMe when `task_count > 1`, `1x4` on HDD/USB HDD (reduces head fighting),
///   and `1x(min(cores, 8))` for single-item batches.
pub fn recommended_batch_concurrency_for_op(
    fast: bool,
    task_count: usize,
    is_unzip: bool,
    sample_path: Option<&Path>,
) -> (usize, usize) {
    if !fast {
        return (1, 1);
    }

    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .max(1);

    if is_unzip {
        return (1, cores.min(4));
    }

    if task_count <= 1 {
        return (1, cores.min(8));
    }

    let storage = sample_path
        .map(detect_storage_class)
        .unwrap_or(StorageClass::Unknown);
    match storage {
        StorageClass::Hdd | StorageClass::UsbHdd => (1, cores.min(4)),
        StorageClass::Nvme | StorageClass::SataSsd | StorageClass::Unknown => {
            let batch_workers = cores.min(2).min(task_count).max(1);
            let per_job_threads = (cores / batch_workers).clamp(1, 2);
            (batch_workers, per_job_threads)
        }
    }
}

/// The result of a single task executed in a batch.
#[derive(Debug)]
pub enum BatchTaskResult {
    Zip(Result<ArchiveResult, ArchiveError>),
    Unzip(Result<ExtractResult, ArchiveError>),
}

/// Coordinates batch processing across multiple archives with controlled concurrency.
pub struct BatchCoordinator {
    max_concurrent_jobs: usize,
}

impl BatchCoordinator {
    /// Creates a new coordinator.
    /// `max_concurrent_jobs`: Number of simultaneous archive jobs (e.g. 2-4 recommended for SSDs).
    pub fn new(max_concurrent_jobs: usize) -> Self {
        let max_jobs = if max_concurrent_jobs == 0 {
            2
        } else {
            max_concurrent_jobs
        };
        Self {
            max_concurrent_jobs: max_jobs,
        }
    }

    /// Executes tasks across worker threads and streams progress updates.
    pub fn execute_batch(
        &self,
        mut tasks: Vec<BatchTask>,
        cancellation: Option<CancellationToken>,
    ) -> (Receiver<ProgressUpdate>, Receiver<(String, BatchTaskResult)>) {
        let (progress_tx, progress_rx) = crossbeam_channel::unbounded();
        let (result_tx, result_rx) = crossbeam_channel::unbounded();

        if tasks.is_empty() {
            return (progress_rx, result_rx);
        }

        let cancellation = cancellation.unwrap_or_default();
        let max_jobs = self.max_concurrent_jobs;
        let total_tasks = tasks.len();

        if max_jobs > 1 {
            let cores = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .max(1);
            let active_workers = max_jobs.min(total_tasks).max(1);
            let capped_threads = (cores / active_workers).max(1);

            for task in &mut tasks {
                match task {
                    BatchTask::Zip { options, .. } | BatchTask::ZipWithScan { options, .. } => {
                        if options.max_threads.is_none() {
                            options.max_threads = Some(capped_threads);
                        }
                    }
                    BatchTask::Unzip { options, .. } => {
                        if options.max_threads.is_none() {
                            options.max_threads = Some(capped_threads);
                        }
                    }
                }
            }
        }

        let worker_count = max_jobs.min(total_tasks);

        let task_slots: Vec<Mutex<Option<BatchTask>>> =
            tasks.into_iter().map(|t| Mutex::new(Some(t))).collect();

        std::thread::spawn(move || {
            let next_index = Arc::new(AtomicUsize::new(0));
            let task_slots = Arc::new(task_slots);
            let shared_pool = Arc::new(Mutex::new(BufferPool::new()));

            let mut worker_handles = Vec::with_capacity(worker_count);

            for _ in 0..worker_count {
                let next_index = next_index.clone();
                let task_slots = task_slots.clone();
                let shared_pool = shared_pool.clone();
                let cancellation = cancellation.clone();
                let progress_tx = progress_tx.clone();
                let result_tx = result_tx.clone();

                let handle = std::thread::spawn(move || {
                    let mut worker_rayon: Option<(usize, rayon::ThreadPool)> = None;
                    loop {
                        if cancellation.check_cancelled().is_err() {
                            break;
                        }

                        let idx = next_index.fetch_add(1, Ordering::SeqCst);
                        if idx >= total_tasks {
                            break;
                        }

                        let Some(task) = task_slots[idx]
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .take()
                        else {
                            continue;
                        };
                        let task_id = task.id().to_string();
                        let task_cancel = cancellation.clone();
                        let tx = progress_tx.clone();

                        let res = match task {
                            BatchTask::Zip {
                                sources,
                                custom_name,
                                options,
                                ..
                            } => {
                                let r = if let Err(e) = task_cancel.check_cancelled() {
                                    Err(e)
                                } else {
                                    match scan_sources(&sources, options.predict_ext) {
                                        Ok(scan_result) => create_archive_from_scan_with_pool(
                                            &sources,
                                            scan_result,
                                            custom_name.as_deref(),
                                            &options,
                                            Some(&task_cancel),
                                            Some(tx),
                                            Some(&task_id),
                                            &shared_pool,
                                        ),
                                        Err(e) => Err(e),
                                    }
                                };
                                BatchTaskResult::Zip(r)
                            }
                            BatchTask::ZipWithScan {
                                sources,
                                scan_result,
                                custom_name,
                                options,
                                ..
                            } => {
                                let r = create_archive_from_scan_with_pool(
                                    &sources,
                                    scan_result,
                                    custom_name.as_deref(),
                                    &options,
                                    Some(&task_cancel),
                                    Some(tx),
                                    Some(&task_id),
                                    &shared_pool,
                                );
                                BatchTaskResult::Zip(r)
                            }
                            BatchTask::Unzip {
                                archive_path,
                                options,
                                ..
                            } => {
                                let desired = options.max_threads.unwrap_or_else(|| {
                                    std::thread::available_parallelism()
                                        .map(|n| n.get().min(8))
                                        .unwrap_or(4)
                                });
                                let rayon_ref = if desired > 1 {
                                    let needs_rebuild = !matches!(
                                        worker_rayon,
                                        Some((n, _)) if n == desired
                                    );
                                    if needs_rebuild {
                                        worker_rayon = rayon::ThreadPoolBuilder::new()
                                            .num_threads(desired)
                                            .build()
                                            .ok()
                                            .map(|p| (desired, p));
                                    }
                                    worker_rayon.as_ref().map(|(_, p)| p)
                                } else {
                                    None
                                };
                                let r = extract_archive_with_resources(
                                    &archive_path,
                                    &options,
                                    Some(&task_cancel),
                                    Some(tx),
                                    Some(&task_id),
                                    &shared_pool,
                                    rayon_ref,
                                );
                                BatchTaskResult::Unzip(r)
                            }
                        };

                        let _ = result_tx.send((task_id, res));
                    }
                });

                worker_handles.push(handle);
            }

            for handle in worker_handles {
                let _ = handle.join();
            }
        });

        (progress_rx, result_rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_batch_execution() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let folder1 = dir.path().join("Folder1");
        let folder2 = dir.path().join("Folder2");
        std::fs::create_dir(&folder1)?;
        std::fs::create_dir(&folder2)?;
        std::fs::write(folder1.join("file.txt"), b"folder 1 data")?;
        std::fs::write(folder2.join("file.txt"), b"folder 2 data")?;

        let tasks = vec![
            BatchTask::Zip {
                id: "job-1".into(),
                sources: vec![folder1],
                custom_name: Some("Folder1Archive".into()),
                options: ZipOptions::default(),
            },
            BatchTask::Zip {
                id: "job-2".into(),
                sources: vec![folder2],
                custom_name: Some("Folder2Archive".into()),
                options: ZipOptions::default(),
            },
        ];

        let coordinator = BatchCoordinator::new(2);
        let (_progress_rx, result_rx) = coordinator.execute_batch(tasks, None);

        let mut completed = 0;
        while let Ok((id, res)) = result_rx.recv() {
            match res {
                BatchTaskResult::Zip(Ok(arch)) => {
                    assert!(arch.output_path.exists());
                    completed += 1;
                }
                BatchTaskResult::Zip(Err(e)) => panic!("Job {} failed with error: {:?}", id, e),
                BatchTaskResult::Unzip(Err(e)) => panic!("Job {} unzip failed with error: {:?}", id, e),
                _ => panic!("Job {} failed", id),
            }
        }

        assert_eq!(completed, 2);
        Ok(())
    }

    #[test]
    fn test_recommended_batch_concurrency() {
        assert_eq!(recommended_batch_concurrency(false, 0), (1, 1));
        assert_eq!(recommended_batch_concurrency(false, 1), (1, 1));
        assert_eq!(recommended_batch_concurrency(false, 8), (1, 1));

        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .max(1);

        assert_eq!(recommended_batch_concurrency(true, 1), (1, cores.min(8)));

        let (workers, per_job) = recommended_batch_concurrency(true, 10);
        assert_eq!(workers, cores.clamp(1, 2));
        assert_eq!(per_job, (cores / workers).clamp(1, 2));
        assert!(workers * per_job <= cores);

        let (workers_two, _) = recommended_batch_concurrency(true, 2);
        assert_eq!(workers_two, cores.clamp(1, 2));

        assert_eq!(
            recommended_batch_concurrency_for_op(true, 10, true, None),
            (1, cores.min(4))
        );
    }

    #[test]
    fn test_batch_cancellation() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let folder1 = dir.path().join("Folder1");
        let folder2 = dir.path().join("Folder2");
        std::fs::create_dir(&folder1)?;
        std::fs::create_dir(&folder2)?;
        std::fs::write(folder1.join("file.txt"), b"folder 1 data")?;
        std::fs::write(folder2.join("file.txt"), b"folder 2 data")?;

        let cancel = CancellationToken::new();
        cancel.cancel();

        let tasks = vec![
            BatchTask::Zip {
                id: "job-1".into(),
                sources: vec![folder1.clone()],
                custom_name: Some("Cancelled1".into()),
                options: ZipOptions::default(),
            },
            BatchTask::Zip {
                id: "job-2".into(),
                sources: vec![folder2.clone()],
                custom_name: Some("Cancelled2".into()),
                options: ZipOptions::default(),
            },
        ];

        let coordinator = BatchCoordinator::new(2);
        let (_progress_rx, result_rx) = coordinator.execute_batch(tasks, Some(cancel));

        let results: Vec<_> = result_rx.iter().collect();
        assert!(results.is_empty());
        assert!(!dir.path().join("Cancelled1.zip").exists());
        assert!(!dir.path().join("Cancelled2.zip").exists());

        Ok(())
    }

    #[test]
    fn test_batch_zip_with_scan() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let small_dir = dir.path().join("Small");
        let large_dir = dir.path().join("Large");
        std::fs::create_dir(&small_dir)?;
        std::fs::create_dir(&large_dir)?;
        std::fs::write(small_dir.join("a.txt"), vec![b'a'; 16])?;
        std::fs::write(large_dir.join("b.txt"), vec![b'b'; 4096])?;

        let small_scan = crate::scanner::scan_sources(std::slice::from_ref(&small_dir), false)?;
        let large_scan = crate::scanner::scan_sources(std::slice::from_ref(&large_dir), false)?;

        let tasks = vec![
            BatchTask::ZipWithScan {
                id: "small-id".into(),
                sources: vec![small_dir],
                scan_result: small_scan,
                custom_name: Some("SmallOut".into()),
                options: ZipOptions {
                    predict_ext: false,
                    ..Default::default()
                },
            },
            BatchTask::ZipWithScan {
                id: "large-id".into(),
                sources: vec![large_dir],
                scan_result: large_scan,
                custom_name: Some("LargeOut".into()),
                options: ZipOptions {
                    predict_ext: false,
                    ..Default::default()
                },
            },
        ];

        let coordinator = BatchCoordinator::new(2);
        let (_progress_rx, result_rx) = coordinator.execute_batch(tasks, None);

        let mut ids = Vec::new();
        for (id, res) in result_rx {
            match res {
                BatchTaskResult::Zip(Ok(arch)) => {
                    assert!(arch.output_path.exists());
                    ids.push(id);
                }
                other => panic!("Unexpected result for {}: {:?}", id, other),
            }
        }
        ids.sort();
        assert_eq!(ids, vec!["large-id".to_string(), "small-id".to_string()]);

        Ok(())
    }
}
