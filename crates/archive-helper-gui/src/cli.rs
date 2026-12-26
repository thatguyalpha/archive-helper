use crate::batch::{
    compute_concurrency_budget_for_op, parallel_scan_items, scan_zip_source, sort_paths_naturally,
};
use archive_helper_core::{
    detect_storage_class, safe_delete_dir_all, BatchCoordinator, BatchTask, BatchTaskResult,
    UnzipOptions, ZipOptions,
};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BenchMode {
    Fast,
    Normal,
    Both,
}

#[derive(Debug)]
pub struct CliConfig {
    bench: bool,
    all_children: bool,
    dir: PathBuf,
    out_dir: Option<PathBuf>,
    log_path: Option<PathBuf>,
    rounds: usize,
    mode: BenchMode,
    predict_ext: bool,
    keep_top_dir: bool,
    keep_mtime: bool,
    keep_tmp: bool,
    workers_override: Option<usize>,
    threads_override: Option<usize>,
    buf_mib_override: Option<usize>,
    sync_writes: bool,
    limit: Option<usize>,
}

impl Default for CliConfig {
    fn default() -> Self {
        Self {
            bench: false,
            all_children: false,
            dir: PathBuf::from("."),
            out_dir: None,
            log_path: None,
            rounds: 2,
            mode: BenchMode::Both,
            predict_ext: true,
            keep_top_dir: true,
            keep_mtime: true,
            keep_tmp: false,
            workers_override: None,
            threads_override: None,
            buf_mib_override: None,
            sync_writes: false,
            limit: None,
        }
    }
}

struct BenchLogger {
    file: Option<std::fs::File>,
}

impl BenchLogger {
    fn new(path: &Path) -> Self {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .ok();
        Self { file }
    }

    fn log(&mut self, msg: &str) {
        println!("{}", msg);
        if let Some(f) = &mut self.file {
            let _ = writeln!(f, "{}", msg);
            let _ = f.flush();
        }
    }
}

struct TempDirGuard {
    path: PathBuf,
    keep: bool,
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if !self.keep && self.path.exists() {
            let _ = safe_delete_dir_all(&self.path, 5, Duration::from_millis(100));
        }
    }
}

fn print_help() {
    println!(
        r#"ArchiveHelper CLI benchmark mode

USAGE:
  ArchiveHelper.exe -bench [OPTIONS]

OPTIONS:
  -bench                   Run CLI benchmark mode instead of GUI
  -all-children            Target all child folders inside -dir
  -dir <path>              Target directory (default: current directory)
  -out <path>              Scratch output directory (default: <dir>/.archive-helper-bench-tmp)
  -log <path>              Log output path (default: <dir>/archive-helper-bench.log)
  -rounds <n>              Number of zip+unzip rounds per mode (default: 2)
  -fast                    Benchmark fast mode only
  -normal                  Benchmark normal mode only
  -both                    Benchmark both normal and fast modes (default)
  -predict-ext             Predict archive extensions (.osz/.osk/.zip) (default: on)
  -no-predict-ext          Always use .zip extension
  -keep-top-dir            Extract archives into named subfolders (default: on)
  -no-keep-top-dir         Extract directly into destination
  -keep-mtime              Preserve file modification timestamps (default: on)
  -no-keep-mtime           Do not preserve modification timestamps
  -keep-tmp                Keep scratch output directory after benchmark
  -h, --help               Show this help message
"#
    );
}

#[derive(Debug, PartialEq, Eq)]
pub enum ResolvedLaunch {
    MainGui { focus: bool },
    QuickOpen(Vec<PathBuf>),
}

#[derive(Debug)]
pub enum LaunchMode {
    MainGui { focus: bool },
    QuickOpen(Vec<PathBuf>),
    Bench(CliConfig),
}

fn parse_args(args: &[String]) -> Result<LaunchMode, String> {
    if args.len() <= 1 {
        return Ok(LaunchMode::MainGui { focus: false });
    }

    let mut cfg = CliConfig::default();
    let mut focus = false;
    let mut positional: Vec<PathBuf> = Vec::new();
    let mut after_double_dash = false;
    let mut i = 1;
    while i < args.len() {
        let arg = args[i].as_str();
        if after_double_dash {
            positional.push(PathBuf::from(arg));
            i += 1;
            continue;
        }
        match arg {
            "--" => after_double_dash = true,
            "-h" | "--help" | "-?" => {
                print_help();
                std::process::exit(0);
            }
            "-bench" | "--bench" => cfg.bench = true,
            "-focus" | "--focus" => focus = true,
            "-all-children" | "--all-children" => cfg.all_children = true,
            "-fast" | "--fast" => cfg.mode = BenchMode::Fast,
            "-normal" | "--normal" => cfg.mode = BenchMode::Normal,
            "-both" | "--both" => cfg.mode = BenchMode::Both,
            "-predict-ext" | "--predict-ext" => cfg.predict_ext = true,
            "-no-predict-ext" | "--no-predict-ext" => cfg.predict_ext = false,
            "-keep-top-dir" | "--keep-top-dir" => cfg.keep_top_dir = true,
            "-no-keep-top-dir" | "--no-keep-top-dir" => cfg.keep_top_dir = false,
            "-keep-mtime" | "--keep-mtime" => cfg.keep_mtime = true,
            "-no-keep-mtime" | "--no-keep-mtime" => cfg.keep_mtime = false,
            "-keep-tmp" | "--keep-tmp" => cfg.keep_tmp = true,
            "-sync" | "--sync" => cfg.sync_writes = true,
            "-workers" | "--workers" => {
                i += 1;
                let val = args.get(i).ok_or("-workers requires a number")?;
                cfg.workers_override = Some(
                    val.parse::<usize>()
                        .map_err(|_| format!("Invalid -workers value: {}", val))?
                        .max(1),
                );
            }
            "-threads" | "--threads" => {
                i += 1;
                let val = args.get(i).ok_or("-threads requires a number")?;
                cfg.threads_override = Some(
                    val.parse::<usize>()
                        .map_err(|_| format!("Invalid -threads value: {}", val))?
                        .max(1),
                );
            }
            "-buf-mib" | "--buf-mib" => {
                i += 1;
                let val = args.get(i).ok_or("-buf-mib requires a number")?;
                cfg.buf_mib_override = Some(
                    val.parse::<usize>()
                        .map_err(|_| format!("Invalid -buf-mib value: {}", val))?
                        .max(1),
                );
            }
            "-limit" | "--limit" => {
                i += 1;
                let val = args.get(i).ok_or("-limit requires a number")?;
                cfg.limit = Some(
                    val.parse::<usize>()
                        .map_err(|_| format!("Invalid -limit value: {}", val))?
                        .max(1),
                );
            }
            "-dir" | "--dir" => {
                i += 1;
                let val = args.get(i).ok_or("-dir requires a path")?;
                cfg.dir = PathBuf::from(val);
            }
            "-out" | "--out" => {
                i += 1;
                let val = args.get(i).ok_or("-out requires a path")?;
                cfg.out_dir = Some(PathBuf::from(val));
            }
            "-log" | "--log" => {
                i += 1;
                let val = args.get(i).ok_or("-log requires a path")?;
                cfg.log_path = Some(PathBuf::from(val));
            }
            "-rounds" | "--rounds" => {
                i += 1;
                let val = args.get(i).ok_or("-rounds requires a number")?;
                cfg.rounds = val
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid -rounds value: {}", val))?
                    .max(1);
            }
            other if !other.starts_with('-') => {
                let p = PathBuf::from(other);
                cfg.dir = p.clone();
                positional.push(p);
            }
            other => return Err(format!("Unknown argument: {}", other)),
        }
        i += 1;
    }

    if cfg.bench {
        return Ok(LaunchMode::Bench(cfg));
    }

    let raw_archives: Vec<PathBuf> = positional
        .into_iter()
        .filter(|p| p.is_file() && archive_helper_core::is_supported_archive_path(p))
        .collect();
    if !raw_archives.is_empty() {
        let archives = archive_helper_core::deduplicate_archive_paths(&raw_archives);
        return Ok(LaunchMode::QuickOpen(archives));
    }

    Ok(LaunchMode::MainGui { focus })
}

fn fmt_gib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0 * 1024.0)
}

fn fmt_mib_s(bytes: u64, secs: f64) -> f64 {
    if secs <= 0.0 {
        0.0
    } else {
        (bytes as f64 / (1024.0 * 1024.0)) / secs
    }
}

fn sync_dir_files(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            sync_dir_files(&path);
        } else if let Ok(f) = OpenOptions::new().write(true).open(&path) {
            let _ = f.sync_all();
        }
    }
}

fn run_zip_round(
    items: &[String],
    out_dir: &Path,
    fast: bool,
    batch_workers: usize,
    per_job_threads: usize,
    buffer_size: usize,
    predict_ext: bool,
    keep_mtime: bool,
    sync_writes: bool,
) -> Result<(Duration, Duration, u64, usize, Vec<PathBuf>), String> {
    std::fs::create_dir_all(out_dir).map_err(|e| format!("Failed to create {}: {}", out_dir.display(), e))?;
    let options = ZipOptions {
        delete_original: false,
        predict_ext,
        keep_mtime,
        destination_dir: Some(out_dir.to_path_buf()),
        buffer_size,
        max_threads: Some(per_job_threads),
    };

    let t_scan = Instant::now();
    let scanned = parallel_scan_items(items, fast, |p| scan_zip_source(p, predict_ext));
    let scan_elapsed = t_scan.elapsed();

    let tasks: Vec<BatchTask> = items
        .iter()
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

    let t_exec = Instant::now();
    let coordinator = BatchCoordinator::new(batch_workers);
    let (_progress_rx, result_rx) = coordinator.execute_batch(tasks, None);

    let mut total_bytes = 0u64;
    let mut total_files = 0usize;
    let mut outputs = Vec::with_capacity(items.len());
    for (id, res) in result_rx {
        match res {
            BatchTaskResult::Zip(Ok(arch)) => {
                total_bytes += arch.bytes_written;
                total_files += arch.files_archived;
                outputs.push(arch.output_path);
            }
            BatchTaskResult::Zip(Err(e)) => return Err(format!("Zip {} failed: {}", id, e)),
            other => return Err(format!("Unexpected zip result for {}: {:?}", id, other)),
        }
    }
    if sync_writes {
        for p in &outputs {
            if let Ok(f) = OpenOptions::new().write(true).open(p) {
                let _ = f.sync_all();
            }
        }
    }
    let exec_elapsed = t_exec.elapsed();
    outputs.sort();
    Ok((scan_elapsed, exec_elapsed, total_bytes, total_files, outputs))
}

fn run_unzip_round(
    archives: &[PathBuf],
    out_dir: &Path,
    batch_workers: usize,
    per_job_threads: usize,
    keep_top_dir: bool,
    keep_mtime: bool,
    sync_writes: bool,
) -> Result<(Duration, u64, usize), String> {
    std::fs::create_dir_all(out_dir).map_err(|e| format!("Failed to create {}: {}", out_dir.display(), e))?;
    let options = UnzipOptions {
        delete_original: false,
        keep_top_dir,
        destination_dir: Some(out_dir.to_path_buf()),
        keep_mtime,
        max_threads: Some(per_job_threads),
        password: None,
    };

    let tasks: Vec<BatchTask> = archives
        .iter()
        .enumerate()
        .map(|(i, p)| BatchTask::Unzip {
            id: format!("item_{}", i),
            archive_path: p.clone(),
            options: options.clone(),
        })
        .collect();

    let t_exec = Instant::now();
    let coordinator = BatchCoordinator::new(batch_workers);
    let (_progress_rx, result_rx) = coordinator.execute_batch(tasks, None);

    let mut total_bytes = 0u64;
    let mut total_files = 0usize;
    for (id, res) in result_rx {
        match res {
            BatchTaskResult::Unzip(Ok(ext)) => {
                total_bytes += ext.bytes_extracted;
                total_files += ext.files_extracted;
            }
            BatchTaskResult::Unzip(Err(e)) => return Err(format!("Unzip {} failed: {}", id, e)),
            other => return Err(format!("Unexpected unzip result for {}: {:?}", id, other)),
        }
    }
    if sync_writes {
        sync_dir_files(out_dir);
    }
    Ok((t_exec.elapsed(), total_bytes, total_files))
}

fn execute_bench(cfg: CliConfig) -> Result<(), String> {
    let dir = cfg
        .dir
        .canonicalize()
        .unwrap_or_else(|_| cfg.dir.clone());
    let log_path = cfg
        .log_path
        .unwrap_or_else(|| dir.join("archive-helper-bench.log"));
    let mut logger = BenchLogger::new(&log_path);

    let scratch_root = cfg
        .out_dir
        .unwrap_or_else(|| dir.join(".archive-helper-bench-tmp"));
    if scratch_root.exists() {
        safe_delete_dir_all(&scratch_root, 5, Duration::from_millis(100))
            .map_err(|e| format!("Failed to clean old scratch dir: {}", e))?;
    }
    std::fs::create_dir_all(&scratch_root)
        .map_err(|e| format!("Failed to create scratch dir: {}", e))?;
    let _guard = TempDirGuard {
        path: scratch_root.clone(),
        keep: cfg.keep_tmp,
    };

    let mut items: Vec<String> = if cfg.all_children {
        std::fs::read_dir(&dir)
            .map_err(|e| format!("Failed to read {}: {}", dir.display(), e))?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| !n.starts_with('.'))
                        .unwrap_or(false)
            })
            .map(|p| p.to_string_lossy().to_string())
            .collect()
    } else {
        vec![dir.to_string_lossy().to_string()]
    };
    sort_paths_naturally(&mut items);
    if let Some(lim) = cfg.limit {
        items.truncate(lim);
    }

    if items.is_empty() {
        return Err(format!("No target folders found in {}", dir.display()));
    }

    let storage_class = detect_storage_class(&dir);
    logger.log(&format!(
        "ArchiveHelper Bench | dir={} | storage={:?} | items={} | rounds={} | sync={} | predict_ext={} | keep_top_dir={} | keep_mtime={}",
        dir.display(),
        storage_class,
        items.len(),
        cfg.rounds,
        cfg.sync_writes,
        cfg.predict_ext,
        cfg.keep_top_dir,
        cfg.keep_mtime
    ));
    logger.log(&format!("Log file: {}", log_path.display()));

    let modes: Vec<(&str, bool, usize, usize, usize, usize, usize)> =
        if cfg.workers_override.is_some() || cfg.threads_override.is_some() || cfg.buf_mib_override.is_some() {
            let (def_w, def_t) =
                compute_concurrency_budget_for_op(true, items.len(), false, Some(&dir));
            let w = cfg.workers_override.unwrap_or(def_w).min(items.len()).max(1);
            let t = cfg.threads_override.unwrap_or(def_t).max(1);
            let buf = cfg.buf_mib_override.unwrap_or(4) * 1024 * 1024;
            vec![("custom", true, w, t, w, t, buf)]
        } else {
            match cfg.mode {
                BenchMode::Normal => {
                    let (zw, zt) =
                        compute_concurrency_budget_for_op(false, items.len(), false, Some(&dir));
                    let (uw, ut) =
                        compute_concurrency_budget_for_op(false, items.len(), true, Some(&dir));
                    vec![("normal", false, zw, zt, uw, ut, 4 * 1024 * 1024)]
                }
                BenchMode::Fast => {
                    let (zw, zt) =
                        compute_concurrency_budget_for_op(true, items.len(), false, Some(&dir));
                    let (uw, ut) =
                        compute_concurrency_budget_for_op(true, items.len(), true, Some(&dir));
                    vec![("fast", true, zw, zt, uw, ut, 4 * 1024 * 1024)]
                }
                BenchMode::Both => {
                    let (nzw, nzt) =
                        compute_concurrency_budget_for_op(false, items.len(), false, Some(&dir));
                    let (nuw, nut) =
                        compute_concurrency_budget_for_op(false, items.len(), true, Some(&dir));
                    let (fzw, fzt) =
                        compute_concurrency_budget_for_op(true, items.len(), false, Some(&dir));
                    let (fuw, fut) =
                        compute_concurrency_budget_for_op(true, items.len(), true, Some(&dir));
                    vec![
                        ("normal", false, nzw, nzt, nuw, nut, 4 * 1024 * 1024),
                        ("fast", true, fzw, fzt, fuw, fut, 4 * 1024 * 1024),
                    ]
                }
            }
        };

    for (mode_name, fast, zip_workers, zip_threads, unzip_workers, unzip_threads, buffer_size) in modes {
        logger.log(&format!(
            "\n=== Mode: {} (zip={}x{}, unzip={}x{}, buf_mib={}) ===",
            mode_name,
            zip_workers,
            zip_threads,
            unzip_workers,
            unzip_threads,
            buffer_size / (1024 * 1024)
        ));

        let mut zip_secs_sum = 0.0;
        let mut unzip_secs_sum = 0.0;
        let mut del_secs_sum = 0.0;
        let mut last_bytes = 0u64;
        let mut last_files = 0usize;

        for round in 1..=cfg.rounds {
            let round_dir = scratch_root.join(format!("{}_r{}", mode_name, round));
            let zip_out = round_dir.join("zips");
            let unzip_out = round_dir.join("unzipped");

            let (scan_t, zip_t, bytes, files, archives) = run_zip_round(
                &items,
                &zip_out,
                fast,
                zip_workers,
                zip_threads,
                buffer_size,
                cfg.predict_ext,
                cfg.keep_mtime,
                cfg.sync_writes,
            )?;
            let (unzip_t, u_bytes, u_files) = run_unzip_round(
                &archives,
                &unzip_out,
                unzip_workers,
                unzip_threads,
                cfg.keep_top_dir,
                cfg.keep_mtime,
                cfg.sync_writes,
            )?;

            let t_del = Instant::now();
            safe_delete_dir_all(&round_dir, 5, Duration::from_millis(100))
                .map_err(|e| format!("Failed to delete {}: {}", round_dir.display(), e))?;
            let del_t = t_del.elapsed();

            zip_secs_sum += zip_t.as_secs_f64();
            unzip_secs_sum += unzip_t.as_secs_f64();
            del_secs_sum += del_t.as_secs_f64();
            last_bytes = bytes;
            last_files = files;

            logger.log(&format!(
                "Round {}/{} | zip: scan={:.2}s exec={:.2}s ({:.1} MiB/s, {:.2} GiB, {} files) | unzip: {:.2}s ({:.1} MiB/s, {:.2} GiB, {} files) | delete: {:.2}s ({:.0} files/s)",
                round,
                cfg.rounds,
                scan_t.as_secs_f64(),
                zip_t.as_secs_f64(),
                fmt_mib_s(bytes, zip_t.as_secs_f64()),
                fmt_gib(bytes),
                files,
                unzip_t.as_secs_f64(),
                fmt_mib_s(u_bytes, unzip_t.as_secs_f64()),
                fmt_gib(u_bytes),
                u_files,
                del_t.as_secs_f64(),
                u_files as f64 / del_t.as_secs_f64().max(0.0001),
            ));
        }

        let r = cfg.rounds as f64;
        let avg_zip = zip_secs_sum / r;
        let avg_unzip = unzip_secs_sum / r;
        let avg_del = del_secs_sum / r;
        logger.log(&format!(
            "Avg ({}) | zip={:.2}s ({:.1} MiB/s) | unzip={:.2}s ({:.1} MiB/s) | delete={:.2}s ({:.0} files/s)",
            mode_name,
            avg_zip,
            fmt_mib_s(last_bytes, avg_zip),
            avg_unzip,
            fmt_mib_s(last_bytes, avg_unzip),
            avg_del,
            last_files as f64 / avg_del.max(0.0001),
        ));
    }

    Ok(())
}

/// Resolves CLI arguments into either a bench run (returning exit code), Quick-Open paths, or MainGui.
pub fn resolve_launch_mode() -> Result<ResolvedLaunch, i32> {
    let args: Vec<String> = std::env::args().collect();
    match parse_args(&args) {
        Ok(LaunchMode::MainGui { focus }) => Ok(ResolvedLaunch::MainGui { focus }),
        Ok(LaunchMode::QuickOpen(paths)) => Ok(ResolvedLaunch::QuickOpen(paths)),
        Ok(LaunchMode::Bench(cfg)) => match execute_bench(cfg) {
            Ok(()) => Err(0),
            Err(e) => {
                eprintln!("Benchmark error: {}", e);
                Err(1)
            }
        },
        Err(e) => {
            eprintln!("Argument error: {}", e);
            print_help();
            Err(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_args_modes() {
        let main_args = vec!["ArchiveHelper.exe".to_string()];
        assert!(matches!(
            parse_args(&main_args).unwrap(),
            LaunchMode::MainGui { focus: false }
        ));

        let focus_args = vec!["ArchiveHelper.exe".to_string(), "--focus".to_string()];
        assert!(matches!(
            parse_args(&focus_args).unwrap(),
            LaunchMode::MainGui { focus: true }
        ));

        let bench_args = vec!["ArchiveHelper.exe".to_string(), "-bench".to_string()];
        assert!(matches!(parse_args(&bench_args).unwrap(), LaunchMode::Bench(_)));

        let tmp = std::env::temp_dir().join(format!("ah_cli_test_{}.zip", std::process::id()));
        std::fs::write(&tmp, b"PK\x03\x04stub").unwrap();
        let qo_args = vec!["ArchiveHelper.exe".to_string(), tmp.to_string_lossy().into_owned()];
        match parse_args(&qo_args).unwrap() {
            LaunchMode::QuickOpen(paths) => assert_eq!(paths, vec![tmp.clone()]),
            other => panic!("Expected QuickOpen, got {other:?}"),
        }
        let _ = std::fs::remove_file(&tmp);
    }
}
