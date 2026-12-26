use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const TRAILER_MAGIC: &[u8; 8] = b"AHSETUP1";
pub const TRAILER_LEN: u64 = 8 + 8 + 8 + 32 + 8; // 64 bytes

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayloadTrailer {
    pub stub_len: u64,
    pub compressed_len: u64,
    pub raw_len: u64,
    pub sha256: [u8; 32],
}

impl PayloadTrailer {
    pub fn to_bytes(&self) -> [u8; TRAILER_LEN as usize] {
        let mut buf = [0u8; TRAILER_LEN as usize];
        buf[0..8].copy_from_slice(&self.stub_len.to_le_bytes());
        buf[8..16].copy_from_slice(&self.compressed_len.to_le_bytes());
        buf[16..24].copy_from_slice(&self.raw_len.to_le_bytes());
        buf[24..56].copy_from_slice(&self.sha256);
        buf[56..64].copy_from_slice(TRAILER_MAGIC);
        buf
    }

    pub fn from_bytes(buf: &[u8; TRAILER_LEN as usize]) -> Option<Self> {
        if &buf[56..64] != TRAILER_MAGIC {
            return None;
        }
        let stub_len = u64::from_le_bytes(buf[0..8].try_into().ok()?);
        let compressed_len = u64::from_le_bytes(buf[8..16].try_into().ok()?);
        let raw_len = u64::from_le_bytes(buf[16..24].try_into().ok()?);
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(&buf[24..56]);
        Some(Self {
            stub_len,
            compressed_len,
            raw_len,
            sha256,
        })
    }
}

pub fn read_trailer(exe_path: &Path) -> Option<PayloadTrailer> {
    let mut file = File::open(exe_path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len < TRAILER_LEN {
        return None;
    }
    file.seek(SeekFrom::End(-(TRAILER_LEN as i64))).ok()?;
    let mut buf = [0u8; TRAILER_LEN as usize];
    file.read_exact(&mut buf).ok()?;
    let trailer = PayloadTrailer::from_bytes(&buf)?;
    let expected = trailer
        .stub_len
        .checked_add(trailer.compressed_len)?
        .checked_add(TRAILER_LEN)?;
    if expected != file_len || trailer.stub_len == 0 || trailer.raw_len == 0 {
        return None;
    }
    Some(trailer)
}

pub fn pack_installer(stub_exe: &Path, src_exe: &Path, out_setup_exe: &Path) -> Result<(u64, u64, u64), String> {
    // Strip any existing overlay if packing from an already-packed executable.
    let stub_len = read_trailer(stub_exe)
        .map(|t| t.stub_len)
        .unwrap_or_else(|| fs::metadata(stub_exe).map(|m| m.len()).unwrap_or(0));
    if stub_len == 0 {
        return Err(format!("Invalid stub executable: {}", stub_exe.display()));
    }

    let raw_bytes = fs::read(src_exe)
        .map_err(|e| format!("Failed reading {}: {e}", src_exe.display()))?;
    let raw_len = raw_bytes.len() as u64;
    if raw_len == 0 {
        return Err("Source executable is empty".to_string());
    }
    let sha_arr: [u8; 32] = Sha256::digest(&raw_bytes).into();

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(6));
    encoder
        .write_all(&raw_bytes)
        .map_err(|e| format!("Compression failed: {e}"))?;
    let compressed = encoder
        .finish()
        .map_err(|e| format!("Compression finish failed: {e}"))?;
    let compressed_len = compressed.len() as u64;

    if let Some(parent) = out_setup_exe.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
    }

    let mut stub_file = File::open(stub_exe)
        .map_err(|e| format!("Failed opening stub {}: {e}", stub_exe.display()))?;
    let mut out_file = File::create(out_setup_exe)
        .map_err(|e| format!("Failed creating {}: {e}", out_setup_exe.display()))?;

    let mut remaining = stub_len;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let to_read = remaining.min(buf.len() as u64) as usize;
        let n = stub_file
            .read(&mut buf[..to_read])
            .map_err(|e| format!("Failed reading stub: {e}"))?;
        if n == 0 {
            return Err("Unexpected EOF while reading stub".to_string());
        }
        out_file
            .write_all(&buf[..n])
            .map_err(|e| format!("Failed writing stub: {e}"))?;
        remaining -= n as u64;
    }

    out_file
        .write_all(&compressed)
        .map_err(|e| format!("Failed writing compressed payload: {e}"))?;
    let trailer = PayloadTrailer {
        stub_len,
        compressed_len,
        raw_len,
        sha256: sha_arr,
    };
    out_file
        .write_all(&trailer.to_bytes())
        .map_err(|e| format!("Failed writing trailer: {e}"))?;
    out_file
        .flush()
        .map_err(|e| format!("Failed flushing setup executable: {e}"))?;

    Ok((stub_len, compressed_len, raw_len))
}

pub fn write_stub_to(setup_exe: &Path, dest_exe: &Path) -> Result<(), String> {
    let stub_len = read_trailer(setup_exe)
        .map(|t| t.stub_len)
        .unwrap_or_else(|| fs::metadata(setup_exe).map(|m| m.len()).unwrap_or(0));
    if stub_len == 0 {
        return Err("Failed to determine uninstaller stub size".to_string());
    }
    if let Some(parent) = dest_exe.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
    }
    let tmp_dest = dest_exe.with_extension("exe.tmp");
    let _ = fs::remove_file(&tmp_dest);
    let mut src = File::open(setup_exe)
        .map_err(|e| format!("Failed opening {}: {e}", setup_exe.display()))?;
    let mut dst = File::create(&tmp_dest)
        .map_err(|e| format!("Failed creating {}: {e}", tmp_dest.display()))?;

    let mut remaining = stub_len;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let to_read = remaining.min(buf.len() as u64) as usize;
        let n = src
            .read(&mut buf[..to_read])
            .map_err(|e| format!("Failed reading stub: {e}"))?;
        if n == 0 {
            let _ = fs::remove_file(&tmp_dest);
            return Err("Unexpected EOF while copying uninstaller".to_string());
        }
        dst.write_all(&buf[..n])
            .map_err(|e| format!("Failed writing uninstaller: {e}"))?;
        remaining -= n as u64;
    }
    dst.flush().map_err(|e| format!("Failed flushing uninstaller: {e}"))?;
    drop(dst);

    let _ = fs::remove_file(dest_exe);
    if let Err(e) = fs::rename(&tmp_dest, dest_exe) {
        let _ = fs::remove_file(&tmp_dest);
        return Err(format!("Failed replacing {}: {e}", dest_exe.display()));
    }
    Ok(())
}

pub fn extract_payload<F>(
    setup_exe: &Path,
    dest_exe: &Path,
    mut on_progress: F,
) -> Result<u64, String>
where
    F: FnMut(u64, u64),
{
    let trailer = read_trailer(setup_exe)
        .ok_or_else(|| "Installer payload is missing or corrupted".to_string())?;
    let mut file = File::open(setup_exe)
        .map_err(|e| format!("Failed opening {}: {e}", setup_exe.display()))?;
    file.seek(SeekFrom::Start(trailer.stub_len))
        .map_err(|e| format!("Failed seeking to payload: {e}"))?;

    if let Some(parent) = dest_exe.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
    }

    let tmp_dest = dest_exe.with_extension("exe.tmp");
    let _ = fs::remove_file(&tmp_dest);
    let mut out = File::create(&tmp_dest)
        .map_err(|e| format!("Failed creating {}: {e}", tmp_dest.display()))?;

    let limited = file.take(trailer.compressed_len);
    let mut decoder = ZlibDecoder::new(limited);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut written: u64 = 0;

    let res: Result<(), String> = (|| {
        loop {
            let n = decoder
                .read(&mut buf)
                .map_err(|e| format!("Decompression failed: {e}"))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])
                .map_err(|e| format!("Failed writing ArchiveHelper.exe: {e}"))?;
            hasher.update(&buf[..n]);
            written += n as u64;
            on_progress(written, trailer.raw_len);
        }
        out.flush()
            .map_err(|e| format!("Failed flushing ArchiveHelper.exe: {e}"))?;
        if written != trailer.raw_len {
            return Err(format!(
                "Payload size mismatch (expected {}, got {written})",
                trailer.raw_len
            ));
        }
        let actual: [u8; 32] = hasher.finalize().into();
        if actual != trailer.sha256 {
            return Err("Payload integrity check (SHA-256) failed".to_string());
        }
        Ok(())
    })();

    drop(out);
    if let Err(err) = res {
        let _ = fs::remove_file(&tmp_dest);
        return Err(err);
    }

    if let Err(e) = replace_file_with_retry(&tmp_dest, dest_exe) {
        let _ = fs::remove_file(&tmp_dest);
        return Err(e);
    }
    Ok(written)
}

fn replace_file_with_retry(src: &Path, dst: &Path) -> Result<(), String> {
    let mut last_err = io::Error::other("rename failed");
    for _ in 0..25 {
        if dst.exists() {
            if let Err(e) = fs::remove_file(dst) {
                last_err = e;
                std::thread::sleep(std::time::Duration::from_millis(200));
                continue;
            }
        }
        match fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = e;
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        }
    }
    Err(format!(
        "Failed replacing {}: {last_err}",
        dst.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pack_extract_and_strip_stub() {
        let dir = std::env::temp_dir().join(format!("ah_payload_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let stub = dir.join("stub.exe");
        let app = dir.join("ArchiveHelper.exe");
        let setup = dir.join("setup.exe");
        let extracted = dir.join("out").join("ArchiveHelper.exe");
        let uninst = dir.join("out").join("uninstall.exe");

        let stub_data = b"MZ-fake-stub-binary-bytes-1234567890";
        let app_data = b"MZ-fake-archive-helper-".repeat(2048);
        fs::write(&stub, stub_data).unwrap();
        fs::write(&app, &app_data).unwrap();

        let (stub_len, comp_len, raw_len) = pack_installer(&stub, &app, &setup).unwrap();
        assert_eq!(stub_len, stub_data.len() as u64);
        assert_eq!(raw_len, app_data.len() as u64);
        assert!(comp_len < raw_len);

        let trailer = read_trailer(&setup).expect("valid trailer");
        assert_eq!(trailer.stub_len, stub_len);
        assert_eq!(trailer.raw_len, raw_len);

        let mut progress_calls = 0usize;
        let written = extract_payload(&setup, &extracted, |_, _| {
            progress_calls += 1;
        })
        .unwrap();
        assert_eq!(written, raw_len);
        assert!(progress_calls >= 1);
        assert_eq!(fs::read(&extracted).unwrap(), app_data);

        write_stub_to(&setup, &uninst).unwrap();
        assert_eq!(fs::read(&uninst).unwrap(), stub_data);
        assert!(read_trailer(&uninst).is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_corrupted_payload_rejected() {
        let dir = std::env::temp_dir().join(format!("ah_payload_corrupt_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let stub = dir.join("stub.exe");
        let app = dir.join("app.exe");
        let setup = dir.join("setup.exe");
        let extracted = dir.join("out.exe");
        fs::write(&stub, b"stub1234").unwrap();
        fs::write(&app, b"payload-bytes-for-hash-check").unwrap();
        pack_installer(&stub, &app, &setup).unwrap();

        // Flip a byte inside the compressed payload area.
        let mut bytes = fs::read(&setup).unwrap();
        bytes[10] ^= 0xFF;
        fs::write(&setup, bytes).unwrap();
        assert!(extract_payload(&setup, &extracted, |_, _| {}).is_err());
        assert!(!extracted.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
