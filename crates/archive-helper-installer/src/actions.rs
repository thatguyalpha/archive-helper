use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_DWORD,
    REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::UI::Shell::{
    IShellLinkW, SHChangeNotify, ShellExecuteW, ShellLink, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, SW_SHOWNORMAL};
use windows_core::{Interface, HSTRING, PCWSTR};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Only standard archive extensions are registered by the installer.
/// Predicted extensions (.osz, .osk, .qp, .qs) are intentionally skipped.
pub const STANDARD_EXTENSIONS: &[(&str, &str)] = &[
    (".zip", "zip"),
    (".rar", "rar"),
    (".7z", "7z"),
    (".tar", "tar"),
    (".gz", "gz"),
    (".tgz", "tgz"),
    (".bz2", "bz2"),
    (".tbz2", "tbz2"),
    (".xz", "xz"),
    (".txz", "txz"),
    (".zst", "zst"),
    (".tzst", "tzst"),
];

/// Older NSIS installers advertised these predicted extensions; clean them up on uninstall
/// if they belong to this copy, without ever registering them on install.
const LEGACY_PREDICTED_EXTENSIONS: &[(&str, &str)] = &[
    (".osz", "osz"),
    (".osk", "osk"),
    (".qp", "qp"),
    (".qs", "qs"),
];

const INSTALL_REG_KEY: &str = r"Software\ArchiveHelper";
const UNINSTALL_REG_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\ArchiveHelper";
const CAPS_REG_KEY: &str = r"Software\ArchiveHelper\Capabilities";

pub fn default_install_dir() -> PathBuf {
    if let Some(existing) = reg_read_string(HKEY_CURRENT_USER, INSTALL_REG_KEY, Some("InstallDir")) {
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    fallback_install_dir()
}

pub fn fallback_install_dir() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local).join("ArchiveHelper");
    }
    PathBuf::from(r"C:\ArchiveHelper")
}

pub fn app_data_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("ArchiveHelper"))
}

pub fn start_menu_shortcut_path() -> Option<PathBuf> {
    let app_data = std::env::var_os("APPDATA")?;
    Some(
        PathBuf::from(app_data)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("ArchiveHelper.lnk"),
    )
}

/// Formats a path concisely for display, replacing `%LOCALAPPDATA%` / `%APPDATA%` prefixes.
pub fn display_path(path: &Path) -> String {
    let raw = path.to_string_lossy().to_string();
    for var in ["LOCALAPPDATA", "APPDATA"] {
        if let Some(val) = std::env::var_os(var) {
            let val_s = val.to_string_lossy();
            let prefix = val_s.trim_end_matches(['\\', '/']);
            if raw.len() >= prefix.len()
                && raw[..prefix.len()].eq_ignore_ascii_case(prefix)
                && (raw.len() == prefix.len()
                    || matches!(raw.as_bytes()[prefix.len()], b'\\' | b'/'))
            {
                return format!("%{var}%{}", &raw[prefix.len()..]);
            }
        }
    }
    raw
}

pub fn normalize_picked_install_dir(picked: &Path) -> PathBuf {
    let is_ah_name = picked
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("ArchiveHelper"));
    if is_ah_name {
        return picked.to_path_buf();
    }
    let is_empty = fs::read_dir(picked)
        .map(|mut it| it.next().is_none())
        .unwrap_or(true);
    if is_empty {
        picked.to_path_buf()
    } else {
        picked.join("ArchiveHelper")
    }
}

pub fn wait_and_delete_old_exe(exe_path: &Path) {
    if !exe_path.exists() {
        return;
    }
    for _ in 0..25 {
        if !exe_path.exists() || fs::remove_file(exe_path).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

pub fn create_start_menu_shortcut(target_exe: &Path, work_dir: &Path) -> Result<(), String> {
    let Some(lnk_path) = start_menu_shortcut_path() else {
        return Err("APPDATA environment variable not set".to_string());
    };
    if let Some(parent) = lnk_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating Start Menu folder: {e}"))?;
    }

    unsafe {
        let co_hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = co_hr.is_ok();
        let res = (|| -> Result<(), String> {
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("Failed creating ShellLink COM object: {e}"))?;
            let target_w = HSTRING::from(target_exe.as_os_str());
            let work_w = HSTRING::from(work_dir.as_os_str());
            let desc_w = HSTRING::from("Archive Helper");
            link.SetPath(&target_w)
                .map_err(|e| format!("SetPath failed: {e}"))?;
            link.SetWorkingDirectory(&work_w)
                .map_err(|e| format!("SetWorkingDirectory failed: {e}"))?;
            link.SetDescription(&desc_w)
                .map_err(|e| format!("SetDescription failed: {e}"))?;
            link.SetIconLocation(&target_w, 0)
                .map_err(|e| format!("SetIconLocation failed: {e}"))?;

            let persist: IPersistFile = link
                .cast()
                .map_err(|e| format!("QueryInterface IPersistFile failed: {e}"))?;
            let lnk_w = HSTRING::from(lnk_path.as_os_str());
            persist
                .Save(&lnk_w, true)
                .map_err(|e| format!("Saving shortcut failed: {e}"))?;
            Ok(())
        })();
        if should_uninit {
            CoUninitialize();
        }
        res
    }
}

/// Registers Archive Helper under HKCU for the 12 standard archive extensions only.
/// Never writes `HKCU\Software\Classes\<ext>` (Default) and never touches predicted extensions.
pub fn register_hkcu(inst_dir: &Path, version: &str) -> Result<(), String> {
    let exe_path = inst_dir.join("ArchiveHelper.exe");
    let uninst_path = inst_dir.join("uninstall.exe");
    let exe_str = exe_path.to_string_lossy().to_string();
    let inst_str = inst_dir.to_string_lossy().to_string();
    let icon_str = format!("\"{exe_str}\",0");
    let command_str = format!("\"{exe_str}\" \"%1\"");
    let uninst_cmd = format!("\"{}\"", uninst_path.to_string_lossy());

    reg_write_sz(HKEY_CURRENT_USER, INSTALL_REG_KEY, Some("InstallDir"), &inst_str)?;
    reg_write_sz(HKEY_CURRENT_USER, UNINSTALL_REG_KEY, Some("DisplayName"), "ArchiveHelper")?;
    reg_write_sz(HKEY_CURRENT_USER, UNINSTALL_REG_KEY, Some("DisplayVersion"), version)?;
    reg_write_sz(HKEY_CURRENT_USER, UNINSTALL_REG_KEY, Some("Publisher"), "archivehelper")?;
    reg_write_sz(HKEY_CURRENT_USER, UNINSTALL_REG_KEY, Some("InstallLocation"), &inst_str)?;
    reg_write_sz(HKEY_CURRENT_USER, UNINSTALL_REG_KEY, Some("UninstallString"), &uninst_cmd)?;
    reg_write_sz(HKEY_CURRENT_USER, UNINSTALL_REG_KEY, Some("DisplayIcon"), &exe_str)?;
    reg_write_dword(HKEY_CURRENT_USER, UNINSTALL_REG_KEY, Some("NoModify"), 1)?;
    reg_write_dword(HKEY_CURRENT_USER, UNINSTALL_REG_KEY, Some("NoRepair"), 1)?;

    let fa_key = format!(r"{CAPS_REG_KEY}\FileAssociations");
    for (ext, label) in STANDARD_EXTENSIONS {
        let prog_id = format!("ArchiveHelper.{label}");
        let base = format!(r"Software\Classes\{prog_id}");
        let friendly = format!("{label} Archive (ArchiveHelper)");

        reg_write_sz(HKEY_CURRENT_USER, &base, None, &friendly)?;
        reg_write_sz(HKEY_CURRENT_USER, &base, Some("FriendlyTypeName"), &friendly)?;
        reg_write_sz(HKEY_CURRENT_USER, &format!(r"{base}\DefaultIcon"), None, &icon_str)?;
        reg_write_sz(
            HKEY_CURRENT_USER,
            &format!(r"{base}\Application"),
            Some("ApplicationName"),
            "ArchiveHelper",
        )?;
        reg_write_sz(
            HKEY_CURRENT_USER,
            &format!(r"{base}\Application"),
            Some("ApplicationDescription"),
            "Fast archive extractor and quick-open launcher",
        )?;
        reg_write_sz(
            HKEY_CURRENT_USER,
            &format!(r"{base}\Application"),
            Some("ApplicationIcon"),
            &icon_str,
        )?;
        reg_write_sz(
            HKEY_CURRENT_USER,
            &format!(r"{base}\shell\open"),
            Some("FriendlyAppName"),
            "ArchiveHelper",
        )?;
        reg_write_sz(
            HKEY_CURRENT_USER,
            &format!(r"{base}\shell\open\command"),
            None,
            &command_str,
        )?;
        reg_write_sz(
            HKEY_CURRENT_USER,
            &format!(r"Software\Classes\{ext}\OpenWithProgids"),
            Some(&prog_id),
            "",
        )?;
        reg_write_sz(HKEY_CURRENT_USER, &fa_key, Some(ext), &prog_id)?;
    }

    reg_write_sz(
        HKEY_CURRENT_USER,
        CAPS_REG_KEY,
        Some("ApplicationName"),
        "ArchiveHelper",
    )?;
    reg_write_sz(
        HKEY_CURRENT_USER,
        CAPS_REG_KEY,
        Some("ApplicationDescription"),
        "Fast archive extractor and quick-open launcher",
    )?;
    reg_write_sz(
        HKEY_CURRENT_USER,
        r"Software\RegisteredApplications",
        Some("ArchiveHelper"),
        CAPS_REG_KEY,
    )?;

    // Drop stale MuiCache entries so Windows picks up the current FileDescription / name.
    let mui_cache = r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache";
    reg_delete_value(HKEY_CURRENT_USER, mui_cache, Some(&format!("{exe_str}.FriendlyAppName")));
    reg_delete_value(HKEY_CURRENT_USER, mui_cache, Some(&format!("{exe_str}.ApplicationCompany")));

    notify_assoc_changed();
    Ok(())
}

pub fn uninstall_hkcu_and_files<F>(
    inst_dir: &Path,
    delete_settings: bool,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(f32),
{
    on_progress(0.10);
    let exe_path = inst_dir.join("ArchiveHelper.exe");
    let expected_cmd = format!("\"{}\" \"%1\"", exe_path.to_string_lossy());

    // Avoid wiping HKCU registration if a separate portable/other copy owns it.
    let current_cmd = reg_read_string(
        HKEY_CURRENT_USER,
        r"Software\Classes\ArchiveHelper.zip\shell\open\command",
        None,
    );
    let owns_reg = current_cmd
        .as_deref()
        .is_none_or(|cmd| cmd.eq_ignore_ascii_case(&expected_cmd));

    if owns_reg {
        let all_cleanup: Vec<(&str, &str)> = STANDARD_EXTENSIONS
            .iter()
            .chain(LEGACY_PREDICTED_EXTENSIONS.iter())
            .copied()
            .collect();
        let total = all_cleanup.len() as f32;
        for (idx, (ext, label)) in all_cleanup.iter().enumerate() {
            let prog_id = format!("ArchiveHelper.{label}");
            reg_delete_tree(HKEY_CURRENT_USER, &format!(r"Software\Classes\{prog_id}"));
            reg_delete_value(
                HKEY_CURRENT_USER,
                &format!(r"Software\Classes\{ext}\OpenWithProgids"),
                Some(&prog_id),
            );
            let ext_key = format!(r"Software\Classes\{ext}");
            if reg_read_string(HKEY_CURRENT_USER, &ext_key, None)
                .is_some_and(|v| v.eq_ignore_ascii_case(&prog_id))
            {
                reg_delete_value(HKEY_CURRENT_USER, &ext_key, None);
            }
            on_progress(0.10 + 0.55 * ((idx + 1) as f32 / total));
        }

        reg_delete_value(
            HKEY_CURRENT_USER,
            r"Software\RegisteredApplications",
            Some("ArchiveHelper"),
        );
        reg_delete_tree(HKEY_CURRENT_USER, CAPS_REG_KEY);
    }

    on_progress(0.72);
    wait_and_delete_old_exe(&exe_path);
    if exe_path.exists() {
        return Err("ArchiveHelper.exe is still running. Close it and try again.".to_string());
    }

    on_progress(0.84);
    if let Some(lnk) = start_menu_shortcut_path() {
        let _ = fs::remove_file(lnk);
    }
    reg_delete_tree(HKEY_CURRENT_USER, UNINSTALL_REG_KEY);
    reg_delete_tree(HKEY_CURRENT_USER, INSTALL_REG_KEY);

    if delete_settings {
        if let Some(data_dir) = app_data_dir() {
            if data_dir.exists() {
                let _ = fs::remove_dir_all(&data_dir);
            }
        }
    }

    notify_assoc_changed();
    on_progress(1.0);
    Ok(())
}

/// Schedules hidden self-removal of `uninstall.exe` and the empty install directory after exit.
pub fn schedule_self_delete(uninst_exe: &Path, inst_dir: &Path) {
    let u = uninst_exe.to_string_lossy().replace('"', "");
    let d = inst_dir.to_string_lossy().replace('"', "");
    let script = format!("ping -n 2 127.0.0.1 >nul & del /f /q \"{u}\" & rmdir \"{d}\"");
    let _ = Command::new("cmd.exe")
        .args(["/d", "/c", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

pub fn open_default_apps() {
    let uri = HSTRING::from("ms-settings:defaultapps?registeredAppUser=ArchiveHelper");
    unsafe {
        ShellExecuteW(None, windows_core::w!("open"), &uri, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

pub fn launch_app_focused(exe_path: &Path) -> Result<(), String> {
    let child = Command::new(exe_path)
        .arg("--focus")
        .spawn()
        .map_err(|e| format!("Failed launching ArchiveHelper.exe: {e}"))?;
    unsafe {
        let _ = AllowSetForegroundWindow(child.id());
    }
    Ok(())
}

fn notify_assoc_changed() {
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
}

fn reg_read_string(hive: HKEY, subkey: &str, value_name: Option<&str>) -> Option<String> {
    unsafe {
        let mut hkey = HKEY::default();
        let sub_w = HSTRING::from(subkey);
        if RegOpenKeyExW(hive, &sub_w, Some(0), KEY_READ, &mut hkey) != ERROR_SUCCESS {
            return None;
        }
        let val_w = value_name.map(HSTRING::from);
        let name_ptr = val_w
            .as_ref()
            .map(|s| PCWSTR::from_raw(s.as_ptr()))
            .unwrap_or(PCWSTR::null());
        let mut data_len = 0u32;
        let mut val_type = REG_VALUE_TYPE(0);
        let res = if RegQueryValueExW(
            hkey,
            name_ptr,
            None,
            Some(&mut val_type),
            None,
            Some(&mut data_len),
        ) == ERROR_SUCCESS
            && data_len >= 2
            && val_type == REG_SZ
        {
            let mut buf = vec![0u8; data_len as usize];
            if RegQueryValueExW(
                hkey,
                name_ptr,
                None,
                Some(&mut val_type),
                Some(buf.as_mut_ptr()),
                Some(&mut data_len),
            ) == ERROR_SUCCESS
            {
                let u16s: Vec<u16> = buf[..data_len as usize]
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                let end = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
                Some(String::from_utf16_lossy(&u16s[..end]))
            } else {
                None
            }
        } else {
            None
        };
        let _ = RegCloseKey(hkey);
        res
    }
}

fn reg_write_sz(
    hive: HKEY,
    subkey: &str,
    value_name: Option<&str>,
    data: &str,
) -> Result<(), String> {
    unsafe {
        let mut hkey = HKEY::default();
        let sub_w = HSTRING::from(subkey);
        let status = RegCreateKeyExW(
            hive,
            &sub_w,
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        );
        if status != ERROR_SUCCESS {
            return Err(format!("RegCreateKeyExW({subkey}) failed: {}", status.0));
        }
        let val_w = value_name.map(HSTRING::from);
        let name_ptr = val_w
            .as_ref()
            .map(|s| PCWSTR::from_raw(s.as_ptr()))
            .unwrap_or(PCWSTR::null());
        let wide: Vec<u16> = data.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
        let set_status = RegSetValueExW(hkey, name_ptr, Some(0), REG_SZ, Some(bytes));
        let _ = RegCloseKey(hkey);
        if set_status != ERROR_SUCCESS {
            return Err(format!("RegSetValueExW({subkey}) failed: {}", set_status.0));
        }
        Ok(())
    }
}

fn reg_write_dword(
    hive: HKEY,
    subkey: &str,
    value_name: Option<&str>,
    data: u32,
) -> Result<(), String> {
    unsafe {
        let mut hkey = HKEY::default();
        let sub_w = HSTRING::from(subkey);
        let status = RegCreateKeyExW(
            hive,
            &sub_w,
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        );
        if status != ERROR_SUCCESS {
            return Err(format!("RegCreateKeyExW({subkey}) failed: {}", status.0));
        }
        let val_w = value_name.map(HSTRING::from);
        let name_ptr = val_w
            .as_ref()
            .map(|s| PCWSTR::from_raw(s.as_ptr()))
            .unwrap_or(PCWSTR::null());
        let bytes = data.to_le_bytes();
        let set_status = RegSetValueExW(hkey, name_ptr, Some(0), REG_DWORD, Some(&bytes));
        let _ = RegCloseKey(hkey);
        if set_status != ERROR_SUCCESS {
            return Err(format!("RegSetValueExW({subkey}) failed: {}", set_status.0));
        }
        Ok(())
    }
}

fn reg_delete_value(hive: HKEY, subkey: &str, value_name: Option<&str>) {
    unsafe {
        let mut hkey = HKEY::default();
        let sub_w = HSTRING::from(subkey);
        if RegOpenKeyExW(hive, &sub_w, Some(0), KEY_SET_VALUE, &mut hkey) == ERROR_SUCCESS {
            let val_w = value_name.map(HSTRING::from);
            let name_ptr = val_w
                .as_ref()
                .map(|s| PCWSTR::from_raw(s.as_ptr()))
                .unwrap_or(PCWSTR::null());
            let _ = RegDeleteValueW(hkey, name_ptr);
            let _ = RegCloseKey(hkey);
        }
    }
}

fn reg_delete_tree(hive: HKEY, subkey: &str) {
    unsafe {
        let sub_w = HSTRING::from(subkey);
        let _ = RegDeleteTreeW(hive, &sub_w);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_standard_extensions_exclude_predicted() {
        assert_eq!(STANDARD_EXTENSIONS.len(), 12);
        for (ext, _) in STANDARD_EXTENSIONS {
            assert!(!matches!(*ext, ".osz" | ".osk" | ".qp" | ".qs"));
        }
    }

    #[test]
    fn test_display_path_localappdata() {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let p = PathBuf::from(local).join("ArchiveHelper");
            assert_eq!(display_path(&p), r"%LOCALAPPDATA%\ArchiveHelper");
        }
    }

    #[test]
    fn test_normalize_picked_install_dir() {
        let dir = std::env::temp_dir().join(format!("ah_pick_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // Empty dir stays as-is
        assert_eq!(normalize_picked_install_dir(&dir), dir);
        // Non-empty dir appends ArchiveHelper
        fs::write(dir.join("marker.txt"), b"x").unwrap();
        assert_eq!(normalize_picked_install_dir(&dir), dir.join("ArchiveHelper"));
        // Already named ArchiveHelper stays as-is
        let named = dir.join("ArchiveHelper");
        fs::create_dir_all(&named).unwrap();
        fs::write(named.join("a.txt"), b"x").unwrap();
        assert_eq!(normalize_picked_install_dir(&named), named);
        let _ = fs::remove_dir_all(&dir);
    }
}
