use crate::error::ArchiveError;
use crate::extract::{extract_archive_with_id, ExtractResult, UnzipOptions};
use crate::progress::{CancellationToken, ProgressUpdate};
use crate::scanner::PreScanResult;
use crate::zip::{
    create_archive_from_scan_with_id, create_archive_with_id, ArchiveResult, ZipOptions,
};
use crossbeam_channel::Receiver;
use std::path::PathBuf;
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

/// Computes recommended `(batch_workers, per_job_threads)` for a batch of `task_count` items.
pub fn recommended_batch_concurrency(fast: bool, task_count: usize) -> (usize, usize) {
    if !fast {
        return (1, 1);
    }

    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .max(1);

    if task_count <= 1 {
        return (1, cores);
    }

    let batch_workers = cores.min(3).min(task_count).max(1);
    let per_job_threads = (cores / batch_workers).max(1);
    (batch_workers, per_job_threads)
}

fn estimate_task_bytes(task: &BatchTask) -> u64 {
    match task {
        BatchTask::ZipWithScan { scan_result, .. } => scan_result.total_bytes,
        BatchTask::Unzip { archive_path, .. } => {
            std::fs::metadata(archive_path).map(|m| m.len()).unwrap_or(0)
        }
        BatchTask::Zip { sources, .. } => sources
            .iter()
            .filter_map(|p| std::fs::metadata(p).ok())
            .map(|m| if m.is_file() { m.len() } else { 0 })
            .sum(),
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

            if total_tasks > 1 {
                tasks.sort_by_cached_key(|t| std::cmp::Reverse(estimate_task_bytes(t)));
            }
        }

        let worker_count = max_jobs.min(total_tasks);

        let task_slots: Vec<Mutex<Option<BatchTask>>> =
            tasks.into_iter().map(|t| Mutex::new(Some(t))).collect();

        std::thread::spawn(move || {
            let next_index = Arc::new(AtomicUsize::new(0));
            let task_slots = Arc::new(task_slots);

            let mut worker_handles = Vec::with_capacity(worker_count);

            for _ in 0..worker_count {
                let next_index = next_index.clone();
                let task_slots = task_slots.clone();
                let cancellation = cancellation.clone();
                let progress_tx = progress_tx.clone();
                let result_tx = result_tx.clone();

                let handle = std::thread::spawn(move || {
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
                                let r = create_archive_with_id(
                                    &sources,
                                    custom_name.as_deref(),
                                    &options,
                                    Some(&task_cancel),
                                    Some(tx),
                                    Some(&task_id),
                                );
                                BatchTaskResult::Zip(r)
                            }
                            BatchTask::ZipWithScan {
                                sources,
                                scan_result,
                                custom_name,
                                options,
                                ..
                            } => {
                                let r = create_archive_from_scan_with_id(
                                    &sources,
                                    scan_result,
                                    custom_name.as_deref(),
                                    &options,
                                    Some(&task_cancel),
                                    Some(tx),
                                    Some(&task_id),
                                );
                                BatchTaskResult::Zip(r)
                            }
                            BatchTask::Unzip {
                                archive_path,
                                options,
                                ..
                            } => {
                                let r = extract_archive_with_id(
                                    &archive_path,
                                    &options,
                                    Some(&task_cancel),
                                    Some(tx),
                                    Some(&task_id),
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

        assert_eq!(recommended_batch_concurrency(true, 1), (1, cores));

        let (workers, per_job) = recommended_batch_concurrency(true, 10);
        assert_eq!(workers, cores.clamp(1, 3));
        assert_eq!(per_job, (cores / workers).max(1));
        assert!(workers * per_job <= cores);

        let (workers_two, _) = recommended_batch_concurrency(true, 2);
        assert_eq!(workers_two, cores.clamp(1, 2));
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
    fn test_batch_zip_with_scan_and_lpt_order() -> Result<(), Box<dyn std::error::Error>> {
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

        // Verify LPT ordering places large task first while preserving ids
        let mut sorted = tasks.clone();
        sorted.sort_by_cached_key(|t| std::cmp::Reverse(estimate_task_bytes(t)));
        assert_eq!(sorted[0].id(), "large-id");
        assert_eq!(sorted[1].id(), "small-id");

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
