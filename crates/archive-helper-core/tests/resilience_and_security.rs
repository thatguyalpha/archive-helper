use archive_helper_core::error::{ArchiveError, ArchiveWarning};
use archive_helper_core::extract::{extract_archive, UnzipOptions};
use archive_helper_core::fs::{normalize_extended_path, normalize_output_path};
use archive_helper_core::journal::{
    cleanup_orphaned_temp_files_at, register_temp_file_at, unregister_temp_file_at,
};
use archive_helper_core::scanner::scan_sources;
use archive_helper_core::zip::{create_archive, ZipOptions};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::tempdir;

#[test]
fn test_zip_slip_prevention() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempdir()?;
    let malicious_zip = dir.path().join("malicious.zip");

    {
        let file = File::create(&malicious_zip)?;
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("../escaped.txt", options)?;
        zip.write_all(b"malicious payload")?;
        zip.finish()?;
    }

    let extract_dir = dir.path().join("safe_target");
    std::fs::create_dir(&extract_dir)?;

    let unzip_opts = UnzipOptions {
        keep_top_dir: false,
        destination_dir: Some(extract_dir.clone()),
        ..Default::default()
    };

    let result = extract_archive(&malicious_zip, &unzip_opts, None, None);
    assert!(result.is_err(), "Zip Slip archive must be rejected");

    let escaped_file = dir.path().join("escaped.txt");
    assert!(!escaped_file.exists(), "Escaped file must not have been created on disk");
    Ok(())
}

#[test]
fn test_extended_path_normalization() {
    let path = std::path::Path::new("C:/Games/osu/Songs/VeryLongDirectoryName");
    let norm = normalize_extended_path(path);
    
    #[cfg(windows)]
    {
        let norm_str = norm.to_string_lossy();
        assert!(norm_str.starts_with(r"\\?\C:\") || norm_str.starts_with(r"\\?\UNC\"), "Should have extended length prefix");
    }
}

#[test]
fn test_resilient_skipping_unreadable_file() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempdir()?;
    let folder = dir.path().join("ResilientFolder");
    std::fs::create_dir(&folder)?;

    std::fs::write(folder.join("good1.txt"), b"good data 1")?;
    std::fs::write(folder.join("good2.txt"), b"good data 2")?;

    // Open exclusively (dwShareMode = 0) so readers hit a sharing violation.
    #[cfg(windows)]
    let _exclusive_file = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .open(folder.join("locked.txt"))?
    };

    let options = ZipOptions {
        predict_ext: false,
        ..Default::default()
    };

    let result = create_archive(&[folder], Some("ResilientArchive"), &options, None, None)?;

    assert!(result.output_path.exists());
    assert_eq!(result.files_archived, 2);

    #[cfg(windows)]
    {
        assert_eq!(result.warnings.len(), 1);
        match &result.warnings[0] {
            ArchiveWarning::FileReadSkipped { path, .. } => {
                assert!(path.to_string_lossy().contains("locked.txt"));
            }
            _ => panic!("Expected FileReadSkipped warning"),
        }
    }

    Ok(())
}

#[test]
fn test_ads_and_reserved_names_rejected() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempdir()?;
    for bad_name in ["readme.txt:Zone.Identifier", "CON.txt", "nested/bad_dot."] {
        let zip_path = dir.path().join("bad.zip");
        {
            let file = File::create(&zip_path)?;
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zip.start_file(bad_name, opts)?;
            zip.write_all(b"payload")?;
            zip.finish()?;
        }
        let target = dir.path().join("out");
        std::fs::create_dir_all(&target)?;
        let res = extract_archive(
            &zip_path,
            &UnzipOptions {
                keep_top_dir: false,
                destination_dir: Some(target),
                ..Default::default()
            },
            None,
            None,
        );
        assert!(
            matches!(res, Err(ArchiveError::ZipSlipDetected(_))),
            "Expected ZipSlipDetected for '{}', got {:?}",
            bad_name,
            res
        );
    }
    Ok(())
}

#[test]
fn test_directory_vs_file_collision_and_stem_sanitization() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempdir()?;
    let zip_path = dir.path().join("foo..zip");
    {
        let file = File::create(&zip_path)?;
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("entry", opts)?;
        zip.write_all(b"file-content")?;
        zip.finish()?;
    }

    let extract_root = dir.path().join("dest");
    std::fs::create_dir_all(extract_root.join("foo").join("entry"))?;

    let res = extract_archive(
        &zip_path,
        &UnzipOptions {
            keep_top_dir: true,
            destination_dir: Some(extract_root.clone()),
            ..Default::default()
        },
        None,
        None,
    )?;

    assert_eq!(res.output_dir, extract_root.join("foo"));
    assert_eq!(
        std::fs::read(extract_root.join("foo").join("entry (1)"))?,
        b"file-content"
    );
    Ok(())
}

#[test]
fn test_delete_original_skipped_when_file_read_skipped() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempdir()?;
    let folder = dir.path().join("KeepOnSkip");
    std::fs::create_dir(&folder)?;
    std::fs::write(folder.join("good.txt"), b"ok")?;

    #[cfg(windows)]
    let _exclusive = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .open(folder.join("locked.txt"))?
    };

    #[cfg(windows)]
    {
        let result = create_archive(
            std::slice::from_ref(&folder),
            Some("KeepOnSkipArchive"),
            &ZipOptions {
                delete_original: true,
                predict_ext: false,
                ..Default::default()
            },
            None,
            None,
        )?;
        assert!(folder.exists(), "Source folder must not be deleted when a file was skipped");
        assert!(folder.join("locked.txt").exists());
        assert!(result
            .warnings
            .iter()
            .any(|w| matches!(w, ArchiveWarning::FileReadSkipped { .. })));
        assert!(result
            .warnings
            .iter()
            .any(|w| matches!(w, ArchiveWarning::DeletionFailed { .. })));
    }
    Ok(())
}

#[test]
fn test_forward_slash_unc_and_journal_unregister_after_delete(
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    {
        assert_eq!(
            normalize_extended_path(Path::new("//server/share/dir/../file.txt")),
            PathBuf::from(r"\\?\UNC\server\share\file.txt")
        );
        assert_eq!(
            normalize_extended_path(Path::new(r"\\?\C:/a/b")),
            PathBuf::from(r"\\?\C:\a\b")
        );
        let out_norm = normalize_output_path(Path::new("rel_out_nonexistent/sub"));
        assert!(out_norm.to_string_lossy().starts_with(r"\\?\"));
    }

    let dir = tempdir()?;
    let journal = dir.path().join("active_tmp_files.json");
    let temp_file = normalize_extended_path(&dir.path().join(".archive-helper-999.tmp"));
    std::fs::write(&temp_file, b"tmp")?;
    register_temp_file_at(&journal, &temp_file);
    std::fs::remove_file(&temp_file)?;
    unregister_temp_file_at(&journal, &temp_file);

    assert!(
        !journal.exists(),
        "Journal must remove stale entry even after temp_file was deleted/renamed"
    );
    assert!(cleanup_orphaned_temp_files_at(&journal).is_empty());
    Ok(())
}

#[cfg(windows)]
#[test]
fn test_long_path_over_260_scan_zip_and_extract() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempdir()?;
    let seg = "a_very_long_segment_for_max_path_validation_0123456789";
    let mut deep_src = normalize_extended_path(dir.path()).join("root_src");
    for _ in 0..5 {
        deep_src = deep_src.join(seg);
    }
    assert!(deep_src.to_string_lossy().len() > 270);
    std::fs::create_dir_all(&deep_src)?;
    let leaf_file = deep_src.join("payload.bin");
    std::fs::write(&leaf_file, b"long-path-ok")?;

    let unprefixed_src = PathBuf::from(
        deep_src
            .to_string_lossy()
            .trim_start_matches(r"\\?\"),
    );
    let scan = scan_sources(std::slice::from_ref(&unprefixed_src), false)?;
    assert_eq!(scan.total_files, 1);

    let out_dir = dir.path().join("zips");
    let res = create_archive(
        std::slice::from_ref(&unprefixed_src),
        Some("LongPath"),
        &ZipOptions {
            destination_dir: Some(out_dir.clone()),
            predict_ext: false,
            delete_original: true,
            ..Default::default()
        },
        None,
        None,
    )?;
    assert!(res.output_path.exists());
    assert!(!deep_src.exists(), "delete_original must delete >260-char dir cleanly");

    let extract_dir = dir.path().join("ext_out");
    let ext = extract_archive(
        &res.output_path,
        &UnzipOptions {
            keep_top_dir: true,
            destination_dir: Some(extract_dir.clone()),
            ..Default::default()
        },
        None,
        None,
    )?;
    assert_eq!(ext.files_extracted, 1);
    assert_eq!(
        std::fs::read(extract_dir.join("LongPath").join("payload.bin"))?,
        b"long-path-ok"
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn test_reparse_point_junction_inside_target_rejected() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempdir()?;
    let outside = dir.path().join("outside");
    let target = dir.path().join("extract_target");
    std::fs::create_dir_all(&outside)?;
    std::fs::create_dir_all(&target)?;

    let junction = target.join("escape");
    let status = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &junction.to_string_lossy(),
            &outside.to_string_lossy(),
        ])
        .output()?;
    if !status.status.success() {
        return Ok(());
    }

    let zip_path = dir.path().join("junc.zip");
    {
        let file = File::create(&zip_path)?;
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("escape/pwn.txt", opts)?;
        zip.write_all(b"evil")?;
        zip.finish()?;
    }

    let res = extract_archive(
        &zip_path,
        &UnzipOptions {
            keep_top_dir: false,
            destination_dir: Some(target),
            ..Default::default()
        },
        None,
        None,
    );
    assert!(matches!(res, Err(ArchiveError::ZipSlipDetected(_))));
    assert!(!outside.join("pwn.txt").exists());
    Ok(())
}
