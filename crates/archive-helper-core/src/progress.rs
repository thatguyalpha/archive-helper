use crate::error::ArchiveError;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Stages of an archive operation lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum OperationStage {
    Scanning,
    Archiving,
    Extracting,
    Finalizing,
    CleaningUp,
    Completed,
    Failed,
    Cancelled,
}

/// Granular progress update for UI and worker consumption.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProgressUpdate {
    /// Identifier for this operation/queue item
    pub operation_id: String,
    /// Display name of the item being archived or extracted
    pub item_name: String,
    /// Current operation stage
    pub stage: OperationStage,
    /// Bytes processed so far
    pub bytes_processed: u64,
    /// Total bytes expected
    pub total_bytes: u64,
    /// Number of files processed so far
    pub files_processed: usize,
    /// Total number of files
    pub total_files: usize,
    /// Name of the file currently being processed
    pub current_file: Option<String>,
    /// Instantaneous throughput in bytes per second
    pub bytes_per_sec: f64,
}

impl ProgressUpdate {
    /// Percentage complete (0.0 to 100.0) based on bytes.
    pub fn percent(&self) -> f32 {
        if self.total_bytes == 0 {
            if self.stage == OperationStage::Completed {
                100.0
            } else {
                0.0
            }
        } else {
            ((self.bytes_processed as f64 / self.total_bytes as f64) * 100.0).clamp(0.0, 100.0) as f32
        }
    }
}

#[derive(Debug)]
struct PauseState {
    mutex: Mutex<bool>,
    condvar: Condvar,
}

/// Thread-safe cancellation and pause token.
#[derive(Debug, Clone)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    pause_state: Arc<PauseState>,
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancellationToken {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            paused: Arc::new(AtomicBool::new(false)),
            pause_state: Arc::new(PauseState {
                mutex: Mutex::new(false),
                condvar: Condvar::new(),
            }),
        }
    }

    /// Sets the token to cancelled state and wakes any paused worker threads.
    pub fn cancel(&self) {
        let mut paused = self
            .pause_state
            .mutex
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.cancelled.store(true, Ordering::Release);
        *paused = false;
        self.paused.store(false, Ordering::Release);
        self.pause_state.condvar.notify_all();
    }

    /// Pauses worker threads at their next checkpoint unless already cancelled.
    pub fn pause(&self) {
        let mut paused = self
            .pause_state
            .mutex
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !self.cancelled.load(Ordering::Acquire) {
            *paused = true;
            self.paused.store(true, Ordering::Release);
        }
    }

    /// Resumes paused worker threads.
    pub fn resume(&self) {
        let mut paused = self
            .pause_state
            .mutex
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *paused = false;
        self.paused.store(false, Ordering::Release);
        self.pause_state.condvar.notify_all();
    }

    /// Toggles pause state and returns the resulting `is_paused` state.
    pub fn toggle_pause(&self) -> bool {
        let mut paused = self
            .pause_state
            .mutex
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.cancelled.load(Ordering::Acquire) {
            *paused = false;
            self.paused.store(false, Ordering::Release);
            self.pause_state.condvar.notify_all();
            return false;
        }
        let next = !*paused;
        *paused = next;
        self.paused.store(next, Ordering::Release);
        if !next {
            self.pause_state.condvar.notify_all();
        }
        next
    }

    /// Returns true if cancellation has been requested.
    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// Returns true if pause is currently active.
    #[inline]
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Helper to return `Err(ArchiveError::Cancelled)` if cancelled, or block while paused.
    #[inline]
    pub fn check_cancelled(&self) -> Result<(), ArchiveError> {
        if self.is_cancelled() {
            return Err(ArchiveError::Cancelled);
        }
        if self.paused.load(Ordering::Acquire) {
            return self.wait_while_paused();
        }
        Ok(())
    }

    #[inline(never)]
    fn wait_while_paused(&self) -> Result<(), ArchiveError> {
        let mut paused = self
            .pause_state
            .mutex
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        while *paused && !self.cancelled.load(Ordering::Acquire) {
            paused = self
                .pause_state
                .condvar
                .wait(paused)
                .unwrap_or_else(|e| e.into_inner());
        }
        if self.cancelled.load(Ordering::Acquire) {
            Err(ArchiveError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Throttled progress reporter (40ms default interval).
pub struct ProgressReporter {
    operation_id: String,
    item_name: String,
    total_bytes: u64,
    total_files: usize,
    last_report: Instant,
    report_interval: Duration,
    last_bytes: u64,
    sender: Option<crossbeam_channel::Sender<ProgressUpdate>>,
}

impl ProgressReporter {
    /// Creates a new reporter with a default 40ms (~25 Hz) throttle interval.
    pub fn new(
        operation_id: String,
        item_name: String,
        total_bytes: u64,
        total_files: usize,
        sender: Option<crossbeam_channel::Sender<ProgressUpdate>>,
    ) -> Self {
        Self {
            operation_id,
            item_name,
            total_bytes,
            total_files,
            last_report: Instant::now() - Duration::from_millis(100),
            report_interval: Duration::from_millis(40),
            last_bytes: 0,
            sender,
        }
    }

    /// Sends a progress report immediately without checking the throttle interval.
    pub fn send_immediate(
        &mut self,
        stage: OperationStage,
        bytes_processed: u64,
        files_processed: usize,
        current_file: Option<String>,
    ) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_report).as_secs_f64();
        let bytes_delta = bytes_processed.saturating_sub(self.last_bytes);
        let bytes_per_sec = if elapsed > 0.001 {
            bytes_delta as f64 / elapsed
        } else {
            0.0
        };

        self.last_report = now;
        self.last_bytes = bytes_processed;

        if let Some(ref tx) = self.sender {
            let _ = tx.send(ProgressUpdate {
                operation_id: self.operation_id.clone(),
                item_name: self.item_name.clone(),
                stage,
                bytes_processed,
                total_bytes: self.total_bytes,
                files_processed,
                total_files: self.total_files,
                current_file,
                bytes_per_sec,
            });
        }
    }

    /// Returns true if the configured throttle interval has elapsed since the last report.
    pub fn should_report(&self) -> bool {
        self.last_report.elapsed() >= self.report_interval
    }

    /// Sends a progress report only if the configured throttle duration (e.g. 40ms) has elapsed.
    pub fn send_throttled(
        &mut self,
        stage: OperationStage,
        bytes_processed: u64,
        files_processed: usize,
        current_file: Option<String>,
    ) {
        if self.should_report() {
            self.send_immediate(stage, bytes_processed, files_processed, current_file);
        }
    }

    /// Sends a throttled progress report, invoking `current_file_fn` only when a report is actually emitted.
    pub fn send_throttled_lazy<F>(
        &mut self,
        stage: OperationStage,
        bytes_processed: u64,
        files_processed: usize,
        current_file_fn: F,
    ) where
        F: FnOnce() -> Option<String>,
    {
        if self.should_report() {
            let current_file = if self.sender.is_some() {
                current_file_fn()
            } else {
                None
            };
            self.send_immediate(stage, bytes_processed, files_processed, current_file);
        }
    }
}

/// Lock-free, low-contention progress reporter for parallel worker threads.
///
/// Uses relaxed atomics for byte and file counters and a CAS-guarded millisecond
/// timestamp throttle so worker threads do not allocate `current_file` strings or
/// contend on channels when updates are throttled.
#[repr(align(64))]
struct CachePadded<T>(T);

pub struct SharedProgress {
    operation_id: String,
    item_name: String,
    total_bytes: u64,
    total_files: usize,
    start: Instant,
    report_interval_ms: u64,
    bytes_processed: CachePadded<AtomicU64>,
    files_processed: CachePadded<AtomicUsize>,
    last_report_ms: CachePadded<AtomicU64>,
    last_bytes: CachePadded<AtomicU64>,
    sender: Option<crossbeam_channel::Sender<ProgressUpdate>>,
}

impl SharedProgress {
    /// Creates a new lock-free shared reporter with a default 40ms (~25 Hz) throttle interval.
    pub fn new(
        operation_id: String,
        item_name: String,
        total_bytes: u64,
        total_files: usize,
        sender: Option<crossbeam_channel::Sender<ProgressUpdate>>,
    ) -> Self {
        Self {
            operation_id,
            item_name,
            total_bytes,
            total_files,
            start: Instant::now() - Duration::from_millis(100),
            report_interval_ms: 40,
            bytes_processed: CachePadded(AtomicU64::new(0)),
            files_processed: CachePadded(AtomicUsize::new(0)),
            last_report_ms: CachePadded(AtomicU64::new(0)),
            last_bytes: CachePadded(AtomicU64::new(0)),
            sender,
        }
    }

    #[inline]
    fn elapsed_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    /// Atomically adds `bytes` to the processed counter and returns the updated total.
    #[inline]
    pub fn add_bytes(&self, bytes: u64) -> u64 {
        self.bytes_processed.0.fetch_add(bytes, Ordering::Relaxed) + bytes
    }

    /// Atomically increments the completed file counter and returns the updated total.
    #[inline]
    pub fn inc_files(&self) -> usize {
        self.files_processed.0.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Returns the total bytes processed so far.
    #[inline]
    pub fn bytes_processed(&self) -> u64 {
        self.bytes_processed.0.load(Ordering::Relaxed)
    }

    /// Returns the total files processed so far.
    #[inline]
    pub fn files_processed(&self) -> usize {
        self.files_processed.0.load(Ordering::Relaxed)
    }

    /// Returns true if a channel is attached and the throttle interval has elapsed.
    #[inline]
    pub fn should_report(&self) -> bool {
        if self.sender.is_none() {
            return false;
        }
        let now_ms = self.elapsed_ms();
        let prev_ms = self.last_report_ms.0.load(Ordering::Relaxed);
        now_ms.saturating_sub(prev_ms) >= self.report_interval_ms
    }

    /// Sends a progress update immediately without checking the throttle interval.
    pub fn send_immediate(&self, stage: OperationStage, current_file: Option<String>) {
        let now_ms = self.elapsed_ms();
        let prev_ms = self.last_report_ms.0.swap(now_ms, Ordering::AcqRel);
        let bytes = self.bytes_processed.0.load(Ordering::Relaxed);
        let files = self.files_processed.0.load(Ordering::Relaxed);
        let prev_bytes = self.last_bytes.0.swap(bytes, Ordering::Relaxed);

        let elapsed_secs = now_ms.saturating_sub(prev_ms) as f64 / 1000.0;
        let bytes_delta = bytes.saturating_sub(prev_bytes);
        let bytes_per_sec = if elapsed_secs > 0.001 {
            bytes_delta as f64 / elapsed_secs
        } else {
            0.0
        };

        if let Some(ref tx) = self.sender {
            let _ = tx.send(ProgressUpdate {
                operation_id: self.operation_id.clone(),
                item_name: self.item_name.clone(),
                stage,
                bytes_processed: bytes,
                total_bytes: self.total_bytes,
                files_processed: files,
                total_files: self.total_files,
                current_file,
                bytes_per_sec,
            });
        }
    }

    /// Attempts to emit a throttled update across concurrent workers without blocking.
    /// Only the single thread winning the CAS invokes `current_file_fn`.
    #[inline]
    pub fn report_throttled_lazy<F>(&self, stage: OperationStage, current_file_fn: F)
    where
        F: FnOnce() -> Option<String>,
    {
        let Some(ref tx) = self.sender else {
            return;
        };

        let now_ms = self.elapsed_ms();
        let prev_ms = self.last_report_ms.0.load(Ordering::Relaxed);
        if now_ms.saturating_sub(prev_ms) < self.report_interval_ms {
            return;
        }

        if self
            .last_report_ms
            .0
            .compare_exchange(prev_ms, now_ms, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }

        let bytes = self.bytes_processed.0.load(Ordering::Relaxed);
        let files = self.files_processed.0.load(Ordering::Relaxed);
        let prev_bytes = self.last_bytes.0.swap(bytes, Ordering::Relaxed);

        let elapsed_secs = now_ms.saturating_sub(prev_ms) as f64 / 1000.0;
        let bytes_delta = bytes.saturating_sub(prev_bytes);
        let bytes_per_sec = if elapsed_secs > 0.001 {
            bytes_delta as f64 / elapsed_secs
        } else {
            0.0
        };

        let _ = tx.send(ProgressUpdate {
            operation_id: self.operation_id.clone(),
            item_name: self.item_name.clone(),
            stage,
            bytes_processed: bytes,
            total_bytes: self.total_bytes,
            files_processed: files,
            total_files: self.total_files,
            current_file: current_file_fn(),
            bytes_per_sec,
        });
    }

    /// Adds `bytes` and emits a throttled progress update lazily if the interval has elapsed.
    #[inline]
    pub fn add_bytes_and_report_lazy<F>(&self, bytes: u64, stage: OperationStage, current_file_fn: F)
    where
        F: FnOnce() -> Option<String>,
    {
        self.add_bytes(bytes);
        self.report_throttled_lazy(stage, current_file_fn);
    }

    /// Increments completed file count and emits a throttled progress update lazily if elapsed.
    #[inline]
    pub fn inc_files_and_report_lazy<F>(&self, stage: OperationStage, current_file_fn: F)
    where
        F: FnOnce() -> Option<String>,
    {
        self.inc_files();
        self.report_throttled_lazy(stage, current_file_fn);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_progress_reporter_lazy_skips_alloc_when_throttled() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut reporter = ProgressReporter::new(
            "op-1".to_string(),
            "item".to_string(),
            1000,
            10,
            Some(tx),
        );

        // Initial report should fire immediately because last_report starts 100ms in the past
        assert!(reporter.should_report());
        reporter.send_immediate(OperationStage::Extracting, 100, 1, None);
        assert!(!reporter.should_report());

        let called = AtomicBool::new(false);
        reporter.send_throttled_lazy(OperationStage::Extracting, 200, 2, || {
            called.store(true, Ordering::SeqCst);
            Some("should_not_run.txt".to_string())
        });
        assert!(!called.load(Ordering::SeqCst));
        assert_eq!(rx.try_iter().count(), 1);
    }

    #[test]
    fn test_shared_progress_lazy_throttle_and_totals() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let shared = SharedProgress::new(
            "op-2".to_string(),
            "archive".to_string(),
            1000,
            4,
            Some(tx),
        );

        shared.send_immediate(OperationStage::Extracting, None);
        assert!(!shared.should_report());

        let called = AtomicBool::new(false);
        shared.add_bytes_and_report_lazy(250, OperationStage::Extracting, || {
            called.store(true, Ordering::SeqCst);
            Some("skipped.txt".to_string())
        });
        shared.inc_files_and_report_lazy(OperationStage::Extracting, || {
            called.store(true, Ordering::SeqCst);
            Some("skipped.txt".to_string())
        });

        assert!(!called.load(Ordering::SeqCst));
        assert_eq!(shared.bytes_processed(), 250);
        assert_eq!(shared.files_processed(), 1);

        std::thread::sleep(Duration::from_millis(50));
        shared.add_bytes_and_report_lazy(250, OperationStage::Extracting, || {
            called.store(true, Ordering::SeqCst);
            Some("emitted.txt".to_string())
        });
        assert!(called.load(Ordering::SeqCst));

        shared.send_immediate(OperationStage::Completed, None);
        let updates: Vec<_> = rx.try_iter().collect();
        assert_eq!(updates.len(), 3);
        assert_eq!(updates[1].current_file.as_deref(), Some("emitted.txt"));
        assert_eq!(updates[1].bytes_processed, 500);
        assert_eq!(updates[2].stage, OperationStage::Completed);
        assert_eq!(updates[2].files_processed, 1);
    }

    #[test]
    fn test_cancellation_token_pause_resume_and_cancel() {
        let token = CancellationToken::new();
        assert!(!token.is_paused());
        assert!(!token.is_cancelled());
        assert!(token.check_cancelled().is_ok());

        token.pause();
        assert!(token.is_paused());

        let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
        let (done_tx, done_rx) = crossbeam_channel::bounded(1);
        let t1 = token.clone();
        let h1 = std::thread::spawn(move || {
            let _ = entered_tx.send(());
            let res = t1.check_cancelled();
            let _ = done_tx.send(res);
        });
        entered_rx.recv().unwrap();
        assert!(done_rx.recv_timeout(Duration::from_millis(40)).is_err());

        token.resume();
        assert!(!token.is_paused());
        assert!(done_rx.recv_timeout(Duration::from_secs(2)).unwrap().is_ok());
        h1.join().unwrap();

        // Cancel while paused wakes worker immediately with Err(Cancelled)
        assert!(token.toggle_pause());
        assert!(token.is_paused());
        let (entered2_tx, entered2_rx) = crossbeam_channel::bounded(1);
        let (done2_tx, done2_rx) = crossbeam_channel::bounded(1);
        let t2 = token.clone();
        let h2 = std::thread::spawn(move || {
            let _ = entered2_tx.send(());
            let res = t2.check_cancelled();
            let _ = done2_tx.send(res);
        });
        entered2_rx.recv().unwrap();
        assert!(done2_rx.recv_timeout(Duration::from_millis(40)).is_err());

        token.cancel();
        assert!(token.is_cancelled());
        assert!(!token.is_paused());
        assert!(matches!(
            done2_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            Err(ArchiveError::Cancelled)
        ));
        h2.join().unwrap();

        // Pause after cancel must remain a no-op
        token.pause();
        assert!(!token.is_paused());
        assert!(!token.toggle_pause());
        assert!(!token.is_paused());
        assert!(matches!(token.check_cancelled(), Err(ArchiveError::Cancelled)));
    }
}
