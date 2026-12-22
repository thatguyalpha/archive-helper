use std::collections::HashMap;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1HwndRenderTarget, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_PROPERTIES,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, DestroyIcon, GetIconInfo, PrivateExtractIconsW, HICON, ICONINFO,
    LR_DEFAULTCOLOR,
};
use windows_core::HSTRING;

use crate::settings::AppSettings;

const PREFERRED_ICON_SIZE: i32 = 64;
const ICON_DISK_MAGIC: &[u8; 4] = b"AHIC";
const ICON_DISK_VERSION: u32 = 1;
const ICON_DISK_HEADER_LEN: usize = 32;

#[derive(Clone)]
pub struct RgbaIcon {
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA pixels suitable for Direct2D.
    pub bgra: Vec<u8>,
}

static RAW_ICON_CACHE: OnceLock<Mutex<HashMap<String, Option<RgbaIcon>>>> = OnceLock::new();

fn raw_cache() -> &'static Mutex<HashMap<String, Option<RgbaIcon>>> {
    RAW_ICON_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn load_ah_icon_raw(ico_bytes: &[u8]) -> Option<RgbaIcon> {
    let key = "__archive_helper_builtin__".to_string();
    if let Some(cached) = raw_cache().lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return cached.clone();
    }
    let icon = extract_from_ico_bytes(ico_bytes, PREFERRED_ICON_SIZE);
    raw_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, icon.clone());
    icon
}

pub fn load_exe_icon_raw(exe_path: &str) -> Option<RgbaIcon> {
    let key = exe_path.to_ascii_lowercase();
    if let Some(cached) = raw_cache().lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return cached.clone();
    }
    let path = Path::new(exe_path);
    let fp = exe_fingerprint(path);
    if let Some((size, mtime)) = fp {
        if let Some(disk_icon) = read_disk_icon_cache(&key, size, mtime) {
            raw_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, Some(disk_icon.clone()));
            return Some(disk_icon);
        }
    }
    let icon = extract_from_exe(path);
    if let (Some(ref ic), Some((size, mtime))) = (&icon, fp) {
        write_disk_icon_cache(&key, size, mtime, ic);
    }
    raw_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, icon.clone());
    icon
}

/// Loads an exe icon ONLY from the in-memory or on-disk cache (never invoking the Windows Shell).
/// Returns `(icon, is_stale)` so callers can refresh in the background after painting.
pub fn load_exe_icon_cached_only(exe_path: &str) -> (Option<RgbaIcon>, bool) {
    let key = exe_path.to_ascii_lowercase();
    if let Some(cached) = raw_cache().lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return (cached.clone(), false);
    }
    let Some(disk_path) = disk_icon_cache_path(&key) else {
        return (None, true);
    };
    let Ok(bytes) = std::fs::read(&disk_path) else {
        return (None, true);
    };
    let Some((icon, cached_size, cached_mtime)) = decode_disk_icon(&bytes) else {
        return (None, true);
    };
    let stale = match exe_fingerprint(Path::new(exe_path)) {
        Some((size, mtime)) => size != cached_size || mtime != cached_mtime,
        None => true,
    };
    raw_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, Some(icon.clone()));
    (Some(icon), stale)
}

fn fnv1a64(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn disk_icon_cache_path(exe_key_lower: &str) -> Option<PathBuf> {
    let dir = AppSettings::app_dir()?.join("icons");
    Some(dir.join(format!("{:016x}.bgra", fnv1a64(exe_key_lower))))
}

fn exe_fingerprint(exe_path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(exe_path).ok()?;
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some((size, mtime))
}

fn encode_disk_icon(size: u64, mtime: u64, icon: &RgbaIcon) -> Vec<u8> {
    let mut buf = Vec::with_capacity(ICON_DISK_HEADER_LEN + icon.bgra.len());
    buf.extend_from_slice(ICON_DISK_MAGIC);
    buf.extend_from_slice(&ICON_DISK_VERSION.to_le_bytes());
    buf.extend_from_slice(&icon.width.to_le_bytes());
    buf.extend_from_slice(&icon.height.to_le_bytes());
    buf.extend_from_slice(&size.to_le_bytes());
    buf.extend_from_slice(&mtime.to_le_bytes());
    buf.extend_from_slice(&icon.bgra);
    buf
}

fn decode_disk_icon(bytes: &[u8]) -> Option<(RgbaIcon, u64, u64)> {
    if bytes.len() < ICON_DISK_HEADER_LEN || &bytes[0..4] != ICON_DISK_MAGIC {
        return None;
    }
    let ver = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    if ver != ICON_DISK_VERSION {
        return None;
    }
    let width = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let height = u32::from_le_bytes(bytes[12..16].try_into().ok()?);
    if width == 0 || height == 0 || width > 512 || height > 512 {
        return None;
    }
    let expected_px = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if bytes.len() != ICON_DISK_HEADER_LEN + expected_px {
        return None;
    }
    let size = u64::from_le_bytes(bytes[16..24].try_into().ok()?);
    let mtime = u64::from_le_bytes(bytes[24..32].try_into().ok()?);
    Some((
        RgbaIcon {
            width,
            height,
            bgra: bytes[ICON_DISK_HEADER_LEN..].to_vec(),
        },
        size,
        mtime,
    ))
}

fn read_disk_icon_cache(exe_key_lower: &str, size: u64, mtime: u64) -> Option<RgbaIcon> {
    let path = disk_icon_cache_path(exe_key_lower)?;
    let bytes = std::fs::read(path).ok()?;
    let (icon, c_size, c_mtime) = decode_disk_icon(&bytes)?;
    if c_size == size && c_mtime == mtime {
        Some(icon)
    } else {
        None
    }
}

fn write_disk_icon_cache(exe_key_lower: &str, size: u64, mtime: u64, icon: &RgbaIcon) {
    let Some(path) = disk_icon_cache_path(exe_key_lower) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, encode_disk_icon(size, mtime, icon));
}

pub fn invalidate_mem_exe_icon(exe_path: &str) {
    raw_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&exe_path.to_ascii_lowercase());
}

fn extract_from_ico_bytes(bytes: &[u8], preferred_size: i32) -> Option<RgbaIcon> {
    if bytes.len() < 6 {
        return None;
    }
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    let mut best: Option<(usize, usize, i32, u16)> = None;
    for i in 0..count {
        let off = 6 + i * 16;
        if off + 16 > bytes.len() {
            break;
        }
        let w = if bytes[off] == 0 { 256 } else { bytes[off] as i32 };
        let bpp = u16::from_le_bytes([bytes[off + 6], bytes[off + 7]]);
        let size = u32::from_le_bytes([bytes[off + 8], bytes[off + 9], bytes[off + 10], bytes[off + 11]]) as usize;
        let data_off = u32::from_le_bytes([bytes[off + 12], bytes[off + 13], bytes[off + 14], bytes[off + 15]]) as usize;
        if data_off + size > bytes.len() {
            continue;
        }
        let better = match best {
            None => true,
            Some((_, _, bw, bbpp)) => {
                let cur_diff = (w - preferred_size).abs();
                let best_diff = (bw - preferred_size).abs();
                if w == preferred_size && bw != preferred_size {
                    true
                } else if w != preferred_size && bw == preferred_size {
                    false
                } else if cur_diff != best_diff && w >= preferred_size {
                    cur_diff < best_diff
                } else if bw < preferred_size && w >= preferred_size {
                    true
                } else {
                    bpp > bbpp
                }
            }
        };
        if better {
            best = Some((data_off, size, w, bpp));
        }
    }
    let (off, len, _, _) = best?;
    unsafe {
        let hicon = CreateIconFromResourceEx(
            &bytes[off..off + len],
            true,
            0x0003_0000,
            preferred_size,
            preferred_size,
            LR_DEFAULTCOLOR,
        )
        .ok()?;
        let res = hicon_to_bgra(hicon);
        let _ = DestroyIcon(hicon);
        res
    }
}

fn extract_from_exe(exe_path: &Path) -> Option<RgbaIcon> {
    if !exe_path.exists() {
        return None;
    }
    let wide = HSTRING::from(exe_path.as_os_str());
    unsafe {
        // Extract high-resolution (64x64) icon directly so 44x44 DIP cards look crisp on HiDPI.
        let units: Vec<u16> = exe_path.as_os_str().encode_wide().collect();
        if units.len() < 260 {
            let mut path_buf = [0u16; 260];
            path_buf[..units.len()].copy_from_slice(&units);
            let mut hicon = HICON::default();
            let mut icon_id = 0u32;
            let extracted = PrivateExtractIconsW(
                &path_buf,
                0,
                PREFERRED_ICON_SIZE,
                PREFERRED_ICON_SIZE,
                Some(std::slice::from_mut(&mut hicon)),
                Some(&mut icon_id),
                LR_DEFAULTCOLOR.0,
            );
            if extracted > 0 && !hicon.0.is_null() {
                let res = hicon_to_bgra(hicon);
                let _ = DestroyIcon(hicon);
                if res.is_some() {
                    return res;
                }
            }
        }

        // Fallback to Shell icon lookup for MSIX/WindowsApps execution aliases.
        let mut sfi = SHFILEINFOW::default();
        let ret = SHGetFileInfoW(
            &wide,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut sfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if ret == 0 || sfi.hIcon.0.is_null() {
            return None;
        }
        let res = hicon_to_bgra(sfi.hIcon);
        let _ = DestroyIcon(sfi.hIcon);
        res
    }
}

unsafe fn hicon_to_bgra(hicon: HICON) -> Option<RgbaIcon> {
    let mut info = ICONINFO::default();
    if GetIconInfo(hicon, &mut info).is_err() {
        return None;
    }

    let res = (|| -> Option<RgbaIcon> {
        let target_hbm = if !info.hbmColor.0.is_null() {
            info.hbmColor
        } else if !info.hbmMask.0.is_null() {
            info.hbmMask
        } else {
            return None;
        };

        let mut bm = BITMAP::default();
        let got = GetObjectW(
            target_hbm.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        );
        if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            return None;
        }
        let width = bm.bmWidth as u32;
        let height = if info.hbmColor.0.is_null() {
            (bm.bmHeight / 2).max(1) as u32
        } else {
            bm.bmHeight as u32
        };

        let hdc = CreateCompatibleDC(None);
        if hdc.0.is_null() {
            return None;
        }

        let mut bi = BITMAPINFO::default();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };

        let mut bgra = vec![0u8; (width * height * 4) as usize];
        let lines = GetDIBits(
            hdc,
            target_hbm,
            0,
            height,
            Some(bgra.as_mut_ptr().cast()),
            &mut bi,
            DIB_RGB_COLORS,
        );
        if lines == 0 {
            let _ = DeleteDC(hdc);
            return None;
        }

        // Legacy icons may supply zeroed alpha with transparency stored in hbmMask.
        let has_nonzero_alpha = bgra.chunks_exact(4).any(|px| px[3] != 0);
        if !has_nonzero_alpha && !info.hbmMask.0.is_null() {
            let mut mask_bi = BITMAPINFO::default();
            mask_bi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let mut mask_buf = vec![0u8; (width * height * 4) as usize];
            if GetDIBits(
                hdc,
                info.hbmMask,
                0,
                height,
                Some(mask_buf.as_mut_ptr().cast()),
                &mut mask_bi,
                DIB_RGB_COLORS,
            ) != 0
            {
                for (px, m) in bgra.chunks_exact_mut(4).zip(mask_buf.chunks_exact(4)) {
                    let is_transparent = m[0] != 0 || m[1] != 0 || m[2] != 0;
                    px[3] = if is_transparent { 0 } else { 255 };
                }
            } else {
                for px in bgra.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
        }

        let _ = DeleteDC(hdc);

        // Premultiply RGB by alpha for Direct2D.
        for px in bgra.chunks_exact_mut(4) {
            let a = px[3] as u32;
            px[0] = ((px[0] as u32 * a + 127) / 255) as u8;
            px[1] = ((px[1] as u32 * a + 127) / 255) as u8;
            px[2] = ((px[2] as u32 * a + 127) / 255) as u8;
        }

        Some(RgbaIcon {
            width,
            height,
            bgra,
        })
    })();

    if !info.hbmColor.0.is_null() {
        let _ = DeleteObject(info.hbmColor.into());
    }
    if !info.hbmMask.0.is_null() {
        let _ = DeleteObject(info.hbmMask.into());
    }
    res
}

pub struct D2dIconCache {
    bitmaps: HashMap<String, Option<ID2D1Bitmap>>,
}

impl D2dIconCache {
    pub fn new() -> Self {
        Self {
            bitmaps: HashMap::new(),
        }
    }

    pub fn clear(&mut self) {
        self.bitmaps.clear();
    }

    pub fn get_or_create_ah(&mut self, rt: &ID2D1HwndRenderTarget, ico_bytes: &[u8]) -> Option<ID2D1Bitmap> {
        let key = "__ah__".to_string();
        if let Some(entry) = self.bitmaps.get(&key) {
            return entry.clone();
        }
        let raw = load_ah_icon_raw(ico_bytes);
        let bmp = raw.and_then(|r| create_bitmap(rt, &r));
        self.bitmaps.insert(key, bmp.clone());
        bmp
    }

    pub fn get_or_create_exe(&mut self, rt: &ID2D1HwndRenderTarget, exe_path: &str) -> Option<ID2D1Bitmap> {
        let key = exe_path.to_ascii_lowercase();
        if let Some(entry) = self.bitmaps.get(&key) {
            return entry.clone();
        }
        let raw = load_exe_icon_raw(exe_path);
        let bmp = raw.and_then(|r| create_bitmap(rt, &r));
        self.bitmaps.insert(key, bmp.clone());
        bmp
    }

    /// Returns a bitmap strictly from memory or disk cache without hitting the Windows Shell.
    /// Returns `(bitmap, needs_bg_refresh)`.
    pub fn get_cached_exe_only(
        &mut self,
        rt: &ID2D1HwndRenderTarget,
        exe_path: &str,
    ) -> (Option<ID2D1Bitmap>, bool) {
        let key = exe_path.to_ascii_lowercase();
        if let Some(entry) = self.bitmaps.get(&key) {
            return (entry.clone(), false);
        }
        let (raw, stale) = load_exe_icon_cached_only(exe_path);
        let bmp = raw.and_then(|r| create_bitmap(rt, &r));
        if bmp.is_some() {
            self.bitmaps.insert(key, bmp.clone());
        }
        (bmp, stale)
    }

    pub fn invalidate_exe(&mut self, exe_path: &str) {
        self.bitmaps.remove(&exe_path.to_ascii_lowercase());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_disk_icon_codec_roundtrip() {
        let icon = RgbaIcon {
            width: 2,
            height: 2,
            bgra: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
        };
        let encoded = encode_disk_icon(123456, 987654, &icon);
        let (decoded, sz, mt) = decode_disk_icon(&encoded).expect("decode should succeed");
        assert_eq!(sz, 123456);
        assert_eq!(mt, 987654);
        assert_eq!(decoded.width, 2);
        assert_eq!(decoded.height, 2);
        assert_eq!(decoded.bgra, icon.bgra);

        // Corrupted magic / truncated payload must fail cleanly.
        assert!(decode_disk_icon(&encoded[..encoded.len() - 1]).is_none());
        let mut bad = encoded.clone();
        bad[0] = b'X';
        assert!(decode_disk_icon(&bad).is_none());
    }
}

fn create_bitmap(rt: &ID2D1HwndRenderTarget, icon: &RgbaIcon) -> Option<ID2D1Bitmap> {
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    unsafe {
        rt.CreateBitmap(
            D2D_SIZE_U {
                width: icon.width,
                height: icon.height,
            },
            Some(icon.bgra.as_ptr().cast()),
            icon.width * 4,
            &props,
        )
        .ok()
    }
}

pub unsafe fn draw_bitmap_in_rect(
    rt: &ID2D1HwndRenderTarget,
    bmp: &ID2D1Bitmap,
    dest: D2D_RECT_F,
    opacity: f32,
) {
    rt.DrawBitmap(
        bmp,
        Some(&dest),
        opacity,
        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
        None,
    );
}
