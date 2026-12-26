pub mod atomic;
pub mod batch;
pub mod error;
pub mod extract;
pub mod fs;
pub mod journal;
pub mod multi_extract;
pub mod multipart;
pub mod progress;
pub mod scanner;
pub mod zip;

pub use atomic::AtomicFileWriter;
pub use batch::{
    BatchCoordinator, BatchTask, BatchTaskResult, StorageClass, detect_storage_class,
    recommended_batch_concurrency, recommended_batch_concurrency_for_op,
};
pub use error::{ArchiveError, ArchiveWarning};
pub use extract::{
    ExtractResult, UnzipOptions, extract_archive, extract_archive_with_id, inspect_zip,
};
pub use multi_extract::{
    ArchiveFormat, archive_display_stem, detect_archive_format, inspect_archive,
    is_supported_archive_path,
};
pub use multipart::{
    MultiVolumeReader, PreparedSplitZip, ResolvedArchive, VolumeKind, archive_total_size,
    canonical_archive_key, deduplicate_archive_paths, prepare_split_zip, resolve_archive,
    resolve_archive_entry_path, sum_volume_sizes,
};
pub use fs::{
    filter_redundant_sources, is_same_or_child_path, normalize_extended_path, open_resilient_read,
    safe_delete_dir_all, safe_delete_file, strip_extended_prefix, validate_archive_name,
};
pub use journal::{
    cleanup_orphaned_temp_files, cleanup_temp_files_in_dir, is_archive_helper_temp_file,
    register_temp_file, unregister_temp_file,
};
pub use progress::{
    CancellationToken, OperationStage, ProgressReporter, ProgressUpdate, SharedProgress,
};
pub use scanner::{
    ArchiveExtension, DiscoveredEntry, PreScanResult, compute_selection_root, scan_sources,
};
pub use zip::{
    ArchiveResult, ZipOptions, create_archive, create_archive_from_scan,
    create_archive_from_scan_with_id, create_archive_with_id, system_time_to_zip_datetime,
};
