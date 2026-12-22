use std::collections::HashSet;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
    KEY_READ, KEY_SET_VALUE, KEY_WOW64_32KEY, KEY_WOW64_64KEY, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::UI::Shell::{
    AssocQueryStringW, SHChangeNotify, ShellExecuteW, ASSOCF_NONE, ASSOCSTR_EXECUTABLE,
    ASSOCSTR_PROGID, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows_core::{HSTRING, PCWSTR, PWSTR};

use crate::settings::CustomManagerEntry;

pub const AH_ID: &str = "archive_helper";

#[derive(Debug, Clone, Copy)]
pub struct AhIdentity {
    pub app_name: &'static str,
    pub display_name: &'static str,
    pub prog_id_prefix: &'static str,
    pub caps_path: &'static str,
}

const INSTALLED_IDENTITY: AhIdentity = AhIdentity {
    app_name: "ArchiveHelper",
    display_name: "ArchiveHelper",
    prog_id_prefix: "ArchiveHelper",
    caps_path: r"Software\ArchiveHelper\Capabilities",
};

const PORTABLE_IDENTITY: AhIdentity = AhIdentity {
    app_name: "ArchiveHelperPortable",
    display_name: "ArchiveHelper (Portable)",
    prog_id_prefix: "ArchiveHelperPortable",
    caps_path: r"Software\ArchiveHelperPortable\Capabilities",
};

pub fn current_identity() -> &'static AhIdentity {
    if crate::updater::detect_install_mode() == crate::updater::InstallMode::Portable {
        &PORTABLE_IDENTITY
    } else {
        &INSTALLED_IDENTITY
    }
}

fn other_identity() -> &'static AhIdentity {
    if crate::updater::detect_install_mode() == crate::updater::InstallMode::Portable {
        &INSTALLED_IDENTITY
    } else {
        &PORTABLE_IDENTITY
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtensionGroup {
    Standard,
    Predicted,
}

#[derive(Debug, Clone, Copy)]
pub struct ExtensionSpec {
    pub ext: &'static str,
    pub group: ExtensionGroup,
}

pub const ALL_EXTENSIONS: &[ExtensionSpec] = &[
    ExtensionSpec { ext: ".zip", group: ExtensionGroup::Standard },
    ExtensionSpec { ext: ".rar", group: ExtensionGroup::Standard },
    ExtensionSpec { ext: ".7z", group: ExtensionGroup::Standard },
    ExtensionSpec { ext: ".tar", group: ExtensionGroup::Standard },
    ExtensionSpec { ext: ".gz", group: ExtensionGroup::Standard },
    ExtensionSpec { ext: ".tgz", group: ExtensionGroup::Standard },
    ExtensionSpec { ext: ".bz2", group: ExtensionGroup::Standard },
    ExtensionSpec { ext: ".tbz2", group: ExtensionGroup::Standard },
    ExtensionSpec { ext: ".xz", group: ExtensionGroup::Standard },
    ExtensionSpec { ext: ".txz", group: ExtensionGroup::Standard },
    ExtensionSpec { ext: ".zst", group: ExtensionGroup::Standard },
    ExtensionSpec { ext: ".tzst", group: ExtensionGroup::Standard },
    // Predicted Zip-based packages created by AH's `predict ext` feature
    ExtensionSpec { ext: ".osz", group: ExtensionGroup::Predicted },
    ExtensionSpec { ext: ".osk", group: ExtensionGroup::Predicted },
    ExtensionSpec { ext: ".qp", group: ExtensionGroup::Predicted },
    ExtensionSpec { ext: ".qs", group: ExtensionGroup::Predicted },
];

#[derive(Debug, Clone)]
pub struct ArchiveManager {
    pub id: String,
    pub name: String,
    pub exe_path: String,
    pub is_ah: bool,
    pub is_custom: bool,
    pub reg_app_name: Option<String>,
    pub reg_app_is_user: bool,
    pub reg_caps_path: Option<String>,
}

struct KnownManagerSpec {
    id: &'static str,
    name: &'static str,
    exe_names: &'static [&'static str],
    default_paths: &'static [&'static str],
    uninstall_match: &'static str,
    reg_app_name: Option<&'static str>,
}

const KNOWN_MANAGERS: &[KnownManagerSpec] = &[
    KnownManagerSpec {
        id: "winrar",
        name: "WinRAR",
        exe_names: &["WinRAR.exe"],
        default_paths: &[
            r"%ProgramFiles%\WinRAR\WinRAR.exe",
            r"%ProgramFiles(x86)%\WinRAR\WinRAR.exe",
        ],
        uninstall_match: "winrar",
        reg_app_name: Some("WinRAR"),
    },
    KnownManagerSpec {
        id: "7zip",
        name: "7-Zip",
        exe_names: &["7zFM.exe"],
        default_paths: &[
            r"%ProgramFiles%\7-Zip\7zFM.exe",
            r"%ProgramFiles(x86)%\7-Zip\7zFM.exe",
        ],
        uninstall_match: "7-zip",
        reg_app_name: Some("7-Zip"),
    },
    KnownManagerSpec {
        id: "peazip",
        name: "PeaZip",
        exe_names: &["peazip.exe"],
        default_paths: &[
            r"%ProgramFiles%\PeaZip\peazip.exe",
            r"%ProgramFiles(x86)%\PeaZip\peazip.exe",
            r"%LOCALAPPDATA%\Programs\PeaZip\peazip.exe",
        ],
        uninstall_match: "peazip",
        reg_app_name: Some("PeaZip"),
    },
    KnownManagerSpec {
        id: "nanazip",
        name: "NanaZip",
        exe_names: &["NanaZipG.exe", "NanaZip.exe"],
        default_paths: &[
            r"%LOCALAPPDATA%\Microsoft\WindowsApps\NanaZipG.exe",
            r"%LOCALAPPDATA%\Microsoft\WindowsApps\NanaZip.exe",
        ],
        uninstall_match: "nanazip",
        reg_app_name: None,
    },
    KnownManagerSpec {
        id: "bandizip",
        name: "Bandizip",
        exe_names: &["Bandizip.exe"],
        default_paths: &[
            r"%ProgramFiles%\Bandizip\Bandizip.exe",
            r"%ProgramFiles(x86)%\Bandizip\Bandizip.exe",
        ],
        uninstall_match: "bandizip",
        reg_app_name: Some("Bandizip"),
    },
    KnownManagerSpec {
        id: "winzip",
        name: "WinZip",
        exe_names: &["winzip64.exe", "winzip32.exe"],
        default_paths: &[
            r"%ProgramFiles%\WinZip\winzip64.exe",
            r"%ProgramFiles(x86)%\WinZip\winzip32.exe",
        ],
        uninstall_match: "winzip",
        reg_app_name: Some("WinZip"),
    },
    KnownManagerSpec {
        id: "breezip",
        name: "BreeZip",
        exe_names: &["BreeZip.exe"],
        default_paths: &[r"%LOCALAPPDATA%\Microsoft\WindowsApps\BreeZip.exe"],
        uninstall_match: "breezip",
        reg_app_name: None,
    },
    KnownManagerSpec {
        id: "explorer",
        name: "Explorer",
        exe_names: &["explorer.exe"],
        default_paths: &[r"%WINDIR%\explorer.exe"],
        uninstall_match: "",
        reg_app_name: Some("File Explorer"),
    },
];

pub fn current_exe_string() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn custom_manager_id(exe_path: &str) -> String {
    format!("custom:{}", exe_path.to_ascii_lowercase())
}

pub fn detect_installed_managers(custom_entries: &[CustomManagerEntry]) -> Vec<ArchiveManager> {
    let mut managers = Vec::new();
    let mut seen_exes = HashSet::new();

    let ah_exe = current_exe_string();
    if !ah_exe.is_empty() {
        seen_exes.insert(ah_exe.to_ascii_lowercase());
    }
    let ident = current_identity();
    managers.push(ArchiveManager {
        id: AH_ID.to_string(),
        name: "AH".to_string(),
        exe_path: ah_exe,
        is_ah: true,
        is_custom: false,
        reg_app_name: Some(ident.app_name.to_string()),
        reg_app_is_user: true,
        reg_caps_path: Some(ident.caps_path.to_string()),
    });

    for spec in KNOWN_MANAGERS {
        if let Some(found_path) = find_known_manager_exe(spec) {
            let lower = found_path.to_ascii_lowercase();
            if seen_exes.insert(lower) {
                let (reg_app_name, reg_app_is_user, reg_caps_path) =
                    find_registered_app(spec.reg_app_name, spec.name, &found_path);
                managers.push(ArchiveManager {
                    id: spec.id.to_string(),
                    name: spec.name.to_string(),
                    exe_path: found_path,
                    is_ah: false,
                    is_custom: false,
                    reg_app_name,
                    reg_app_is_user,
                    reg_caps_path,
                });
            }
        }
    }

    for entry in custom_entries {
        if entry.exe_path.trim().is_empty() || !Path::new(&entry.exe_path).exists() {
            continue;
        }
        let lower = entry.exe_path.to_ascii_lowercase();
        if seen_exes.insert(lower) {
            let (reg_app_name, reg_app_is_user, reg_caps_path) =
                find_registered_app(None, &entry.name, &entry.exe_path);
            managers.push(ArchiveManager {
                id: custom_manager_id(&entry.exe_path),
                name: entry.name.clone(),
                exe_path: entry.exe_path.clone(),
                is_ah: false,
                is_custom: true,
                reg_app_name,
                reg_app_is_user,
                reg_caps_path,
            });
        }
    }

    managers
}

fn expand_env_vars(template: &str) -> String {
    let mut out = template.to_string();
    for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA", "WINDIR", "APPDATA"] {
        let token = format!("%{var}%");
        if out.contains(&token) {
            if let Ok(val) = std::env::var(var) {
                out = out.replace(&token, &val);
            }
        }
    }
    out
}

fn find_known_manager_exe(spec: &KnownManagerSpec) -> Option<String> {
    // 1. Standard install paths & MSIX app execution aliases
    for tmpl in spec.default_paths {
        let expanded = expand_env_vars(tmpl);
        if Path::new(&expanded).exists() {
            return Some(expanded);
        }
    }

    // 2. Registry App Paths (HKCU + HKLM 64/32)
    for exe in spec.exe_names {
        let subkey = format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
        for (hive, flags) in [
            (HKEY_CURRENT_USER, KEY_READ),
            (HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_64KEY),
            (HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_32KEY),
        ] {
            if let Some(val) = reg_read_string(hive, &subkey, None, flags) {
                let cleaned = clean_exe_path(&val);
                if Path::new(&cleaned).exists() {
                    return Some(cleaned);
                }
            }
        }
    }

    // 3. Registry Uninstall keys
    if !spec.uninstall_match.is_empty() {
        for (hive, flags) in [
            (HKEY_CURRENT_USER, KEY_READ),
            (HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_64KEY),
            (HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_32KEY),
        ] {
            if let Some(found) =
                find_exe_in_uninstall(hive, flags, spec.uninstall_match, spec.exe_names)
            {
                return Some(found);
            }
        }
    }

    None
}

fn clean_exe_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    if let Some((before_comma, _)) = trimmed.split_once(',') {
        return before_comma.trim().trim_matches('"').to_string();
    }
    trimmed.to_string()
}

fn find_exe_in_uninstall(
    hive: HKEY,
    flags: windows::Win32::System::Registry::REG_SAM_FLAGS,
    match_sub: &str,
    exe_names: &[&str],
) -> Option<String> {
    let root = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
    unsafe {
        let mut hkey = HKEY::default();
        let wide_root = HSTRING::from(root);
        if RegOpenKeyExW(hive, &wide_root, Some(0), flags, &mut hkey) != ERROR_SUCCESS {
            return None;
        }
        let mut idx = 0u32;
        let mut name_buf = [0u16; 256];
        let result = loop {
            let mut name_len = name_buf.len() as u32;
            let status = RegEnumKeyExW(
                hkey,
                idx,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                None,
                None,
                None,
            );
            if status != ERROR_SUCCESS {
                break None;
            }
            idx += 1;
            let sub_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            let full_sub = format!(r"{root}\{sub_name}");
            let display_name = reg_read_string(hive, &full_sub, Some("DisplayName"), flags)
                .unwrap_or_default()
                .to_ascii_lowercase();
            if !sub_name.to_ascii_lowercase().contains(match_sub)
                && !display_name.contains(match_sub)
            {
                continue;
            }
            if let Some(loc) = reg_read_string(hive, &full_sub, Some("InstallLocation"), flags) {
                let loc = loc.trim().trim_matches('"');
                if !loc.is_empty() {
                    for exe in exe_names {
                        let candidate = Path::new(loc).join(exe);
                        if candidate.exists() {
                            return Some(candidate.to_string_lossy().into_owned());
                        }
                    }
                }
            }
            if let Some(icon) = reg_read_string(hive, &full_sub, Some("DisplayIcon"), flags) {
                let cleaned = clean_exe_path(&icon);
                let lower = cleaned.to_ascii_lowercase();
                if exe_names.iter().any(|e| lower.ends_with(&e.to_ascii_lowercase()))
                    && Path::new(&cleaned).exists()
                {
                    break Some(cleaned);
                }
            }
        };
        let _ = RegCloseKey(hkey);
        result
    }
}

fn reg_read_string(
    hive: HKEY,
    subkey: &str,
    value_name: Option<&str>,
    flags: windows::Win32::System::Registry::REG_SAM_FLAGS,
) -> Option<String> {
    unsafe {
        let mut hkey = HKEY::default();
        let wide_sub = HSTRING::from(subkey);
        if RegOpenKeyExW(hive, &wide_sub, Some(0), flags, &mut hkey) != ERROR_SUCCESS {
            return None;
        }
        let val_wide = value_name.map(HSTRING::from);
        let val_ptr = val_wide
            .as_ref()
            .map(|h| PCWSTR(h.as_ptr()))
            .unwrap_or(PCWSTR::null());

        let mut size = 0u32;
        let query_ok = RegQueryValueExW(hkey, val_ptr, None, None, None, Some(&mut size));
        if query_ok != ERROR_SUCCESS || size == 0 {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let read_ok = RegQueryValueExW(
            hkey,
            val_ptr,
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        if read_ok != ERROR_SUCCESS {
            return None;
        }
        let u16s: Vec<u16> = buf[..size as usize]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let end = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
        Some(String::from_utf16_lossy(&u16s[..end]))
    }
}

fn reg_write_sz(hive: HKEY, subkey: &str, value_name: Option<&str>, data: &str) -> Result<(), String> {
    unsafe {
        let mut hkey = HKEY::default();
        let wide_sub = HSTRING::from(subkey);
        let status = RegCreateKeyExW(
            hive,
            &wide_sub,
            Some(0),
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        );
        if status != ERROR_SUCCESS {
            return Err(format!("Failed to open/create key {subkey}: {:?}", status));
        }
        let val_wide = value_name.map(HSTRING::from);
        let val_ptr = val_wide
            .as_ref()
            .map(|h| PCWSTR(h.as_ptr()))
            .unwrap_or(PCWSTR::null());
        let wide_data: Vec<u16> = data.encode_utf16().chain(Some(0)).collect();
        let byte_slice = std::slice::from_raw_parts(
            wide_data.as_ptr().cast::<u8>(),
            wide_data.len() * std::mem::size_of::<u16>(),
        );
        let set_status = RegSetValueExW(hkey, val_ptr, Some(0), REG_SZ, Some(byte_slice));
        let _ = RegCloseKey(hkey);
        if set_status != ERROR_SUCCESS {
            return Err(format!("Failed to write value to {subkey}: {:?}", set_status));
        }
        Ok(())
    }
}

fn reg_delete_value(hive: HKEY, subkey: &str, value_name: Option<&str>) {
    unsafe {
        let mut hkey = HKEY::default();
        let wide_sub = HSTRING::from(subkey);
        if RegOpenKeyExW(hive, &wide_sub, Some(0), KEY_SET_VALUE, &mut hkey) == ERROR_SUCCESS {
            let val_wide = value_name.map(HSTRING::from);
            let val_ptr = val_wide
                .as_ref()
                .map(|h| PCWSTR(h.as_ptr()))
                .unwrap_or(PCWSTR::null());
            let _ = RegDeleteValueW(hkey, val_ptr);
            let _ = RegCloseKey(hkey);
        }
    }
}

fn reg_enum_value_names(
    hive: HKEY,
    subkey: &str,
    flags: windows::Win32::System::Registry::REG_SAM_FLAGS,
) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let mut hkey = HKEY::default();
        let wide_sub = HSTRING::from(subkey);
        if RegOpenKeyExW(hive, &wide_sub, Some(0), flags, &mut hkey) != ERROR_SUCCESS {
            return out;
        }
        let mut idx = 0u32;
        let mut name_buf = [0u16; 256];
        loop {
            let mut name_len = name_buf.len() as u32;
            let status = RegEnumValueW(
                hkey,
                idx,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                None,
                None,
                None,
            );
            if status != ERROR_SUCCESS {
                break;
            }
            idx += 1;
            let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            if !name.is_empty() {
                out.push(name);
            }
        }
        let _ = RegCloseKey(hkey);
    }
    out
}

fn reg_delete_tree(hive: HKEY, subkey: &str) {
    unsafe {
        let wide_sub = HSTRING::from(subkey);
        let _ = RegDeleteTreeW(hive, &wide_sub);
    }
}

fn ah_prog_id_for(ident: &AhIdentity, ext: &str) -> String {
    let trimmed = ext.trim_start_matches('.');
    format!("{}.{trimmed}", ident.prog_id_prefix)
}

fn ah_prog_id(ext: &str) -> String {
    ah_prog_id_for(current_identity(), ext)
}

fn is_identity_registered(ident: &AhIdentity) -> bool {
    reg_read_string(
        HKEY_CURRENT_USER,
        r"Software\RegisteredApplications",
        Some(ident.app_name),
        KEY_READ,
    )
    .is_some()
}

pub fn is_other_mode_registered() -> bool {
    is_identity_registered(other_identity())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationState {
    Unregistered {
        current_mode: crate::updater::InstallMode,
        current_exe: String,
    },
    RegisteredCurrent {
        mode: crate::updater::InstallMode,
        exe_path: String,
    },
    ConflictOther {
        current_mode: crate::updater::InstallMode,
        current_exe: String,
        registered_exe: String,
        missing_on_disk: bool,
    },
}

fn parse_command_exe(cmd: &str) -> String {
    let trimmed = cmd.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some((quoted, _)) = rest.split_once('"') {
            return quoted.trim().to_string();
        }
    }
    if let Some((first, _)) = trimmed.split_once(' ') {
        return first.trim().to_string();
    }
    trimmed.to_string()
}

fn normalize_exe_cmp(path: &str) -> String {
    let p = Path::new(path);
    let canon = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    archive_helper_core::strip_extended_prefix(&canon)
        .to_string_lossy()
        .trim()
        .to_ascii_lowercase()
}

fn read_registered_exe_for(ident: &AhIdentity) -> Option<String> {
    for spec in ALL_EXTENSIONS {
        let prog_id = ah_prog_id_for(ident, spec.ext);
        let cmd_key = format!(r"Software\Classes\{prog_id}\shell\open\command");
        if let Some(cmd) = reg_read_string(HKEY_CURRENT_USER, &cmd_key, None, KEY_READ) {
            let exe = parse_command_exe(&cmd);
            if !exe.is_empty() {
                return Some(exe);
            }
        }
    }
    None
}

pub fn inspect_registration_state() -> RegistrationState {
    let current_mode = crate::updater::detect_install_mode();
    let ident = current_identity();
    let current_exe = current_exe_string();
    let has_reg_app = is_identity_registered(ident);
    let reg_exe_opt = read_registered_exe_for(ident);

    match (has_reg_app, reg_exe_opt) {
        (false, None) => RegistrationState::Unregistered {
            current_mode,
            current_exe,
        },
        (_, Some(reg_exe)) => {
            if !current_exe.is_empty()
                && normalize_exe_cmp(&reg_exe) == normalize_exe_cmp(&current_exe)
            {
                if has_reg_app {
                    RegistrationState::RegisteredCurrent {
                        mode: current_mode,
                        exe_path: current_exe,
                    }
                } else {
                    RegistrationState::Unregistered {
                        current_mode,
                        current_exe,
                    }
                }
            } else {
                let missing_on_disk = !Path::new(&reg_exe).exists();
                RegistrationState::ConflictOther {
                    current_mode,
                    current_exe,
                    registered_exe: reg_exe,
                    missing_on_disk,
                }
            }
        }
        (true, None) => RegistrationState::ConflictOther {
            current_mode,
            current_exe,
            registered_exe: "(unknown / incomplete entry)".to_string(),
            missing_on_disk: true,
        },
    }
}

pub fn shorten_path_middle(path: &str, max_chars: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= max_chars || max_chars < 12 {
        return path.to_string();
    }
    let keep = (max_chars - 3) / 2;
    let head: String = chars[..keep].iter().collect();
    let tail: String = chars[chars.len() - keep..].iter().collect();
    format!("{head}...{tail}")
}

pub fn register_archive_helper_hkcu() -> Result<(), String> {
    let ident = current_identity();
    let exe = current_exe_string();
    if exe.is_empty() {
        return Err("Could not determine ArchiveHelper executable path".to_string());
    }
    let command = format!("\"{exe}\" \"%1\"");
    let icon = format!("\"{exe}\",0");

    for spec in ALL_EXTENSIONS {
        let prog_id = ah_prog_id_for(ident, spec.ext);
        let base = format!(r"Software\Classes\{prog_id}");
        let friendly = format!(
            "{} Archive ({})",
            spec.ext.trim_start_matches('.').to_ascii_uppercase(),
            ident.display_name
        );
        reg_write_sz(HKEY_CURRENT_USER, &base, None, &friendly)?;
        reg_write_sz(HKEY_CURRENT_USER, &base, Some("FriendlyTypeName"), &friendly)?;
        reg_write_sz(HKEY_CURRENT_USER, &format!(r"{base}\DefaultIcon"), None, &icon)?;
        reg_write_sz(
            HKEY_CURRENT_USER,
            &format!(r"{base}\Application"),
            Some("ApplicationName"),
            ident.display_name,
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
            &icon,
        )?;
        reg_write_sz(
            HKEY_CURRENT_USER,
            &format!(r"{base}\shell\open"),
            Some("FriendlyAppName"),
            ident.display_name,
        )?;
        reg_write_sz(HKEY_CURRENT_USER, &format!(r"{base}\shell\open\command"), None, &command)?;

        reg_write_sz(
            HKEY_CURRENT_USER,
            &format!(r"{}\FileAssociations", ident.caps_path),
            Some(spec.ext),
            &prog_id,
        )?;
        // Also advertise in OpenWithProgids so this identity appears in Windows "Open with"
        reg_write_sz(
            HKEY_CURRENT_USER,
            &format!(r"Software\Classes\{}\OpenWithProgids", spec.ext),
            Some(&prog_id),
            "",
        )?;
    }

    reg_write_sz(HKEY_CURRENT_USER, ident.caps_path, Some("ApplicationName"), ident.display_name)?;
    reg_write_sz(
        HKEY_CURRENT_USER,
        ident.caps_path,
        Some("ApplicationDescription"),
        "Fast archive extractor and quick-open launcher",
    )?;
    reg_write_sz(
        HKEY_CURRENT_USER,
        r"Software\RegisteredApplications",
        Some(ident.app_name),
        ident.caps_path,
    )?;
    // Drop any stale MuiCache entry for this exe so Windows picks up the updated
    // FileDescription / ApplicationName instead of an older cached name (e.g. "archive-helper-gui").
    let mui_cache = r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache";
    reg_delete_value(
        HKEY_CURRENT_USER,
        mui_cache,
        Some(&format!("{exe}.FriendlyAppName")),
    );
    reg_delete_value(
        HKEY_CURRENT_USER,
        mui_cache,
        Some(&format!("{exe}.ApplicationCompany")),
    );
    notify_assoc_changed();
    Ok(())
}

pub fn unregister_archive_helper_hkcu() -> Result<(), String> {
    let ident = current_identity();
    for spec in ALL_EXTENSIONS {
        let prog_id = ah_prog_id_for(ident, spec.ext);
        reg_delete_tree(HKEY_CURRENT_USER, &format!(r"Software\Classes\{prog_id}"));

        // Remove HKCU\<ext> default only if it currently points to this identity
        let ext_key = format!(r"Software\Classes\{}", spec.ext);
        if reg_read_string(HKEY_CURRENT_USER, &ext_key, None, KEY_READ)
            .is_some_and(|v| v.eq_ignore_ascii_case(&prog_id))
        {
            unsafe {
                let mut hkey = HKEY::default();
                let wide_sub = HSTRING::from(ext_key.as_str());
                if RegOpenKeyExW(HKEY_CURRENT_USER, &wide_sub, Some(0), KEY_SET_VALUE, &mut hkey)
                    == ERROR_SUCCESS
                {
                    let _ = RegDeleteValueW(hkey, PCWSTR::null());
                    let _ = RegCloseKey(hkey);
                }
            }
        }
        unsafe {
            let mut hkey = HKEY::default();
            let ow_key = HSTRING::from(format!(r"Software\Classes\{}\OpenWithProgids", spec.ext));
            if RegOpenKeyExW(HKEY_CURRENT_USER, &ow_key, Some(0), KEY_SET_VALUE, &mut hkey)
                == ERROR_SUCCESS
            {
                let pid_w = HSTRING::from(prog_id.as_str());
                let _ = RegDeleteValueW(hkey, &pid_w);
                let _ = RegCloseKey(hkey);
            }
        }
    }
    reg_delete_tree(HKEY_CURRENT_USER, ident.caps_path);
    unsafe {
        let mut hkey = HKEY::default();
        let reg_apps = HSTRING::from(r"Software\RegisteredApplications");
        if RegOpenKeyExW(HKEY_CURRENT_USER, &reg_apps, Some(0), KEY_SET_VALUE, &mut hkey)
            == ERROR_SUCCESS
        {
            let app_w = HSTRING::from(ident.app_name);
            let _ = RegDeleteValueW(hkey, &app_w);
            let _ = RegCloseKey(hkey);
        }
    }
    notify_assoc_changed();
    Ok(())
}

fn notify_assoc_changed() {
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
}

fn assoc_query_string(ext: &str, kind: windows::Win32::UI::Shell::ASSOCSTR) -> Option<String> {
    let ext_wide = HSTRING::from(ext);
    unsafe {
        let mut len = 0u32;
        let _ = AssocQueryStringW(ASSOCF_NONE, kind, &ext_wide, PCWSTR::null(), None, &mut len);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        let hr = AssocQueryStringW(
            ASSOCF_NONE,
            kind,
            &ext_wide,
            PCWSTR::null(),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        );
        if hr.is_err() || len == 0 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    }
}

/// Returns the matching `ArchiveManager::id` for the current live Windows default app on `ext`.
pub fn query_os_default_manager_id(ext: &str, managers: &[ArchiveManager]) -> Option<String> {
    let prog_id = assoc_query_string(ext, ASSOCSTR_PROGID).unwrap_or_default();
    let exe = assoc_query_string(ext, ASSOCSTR_EXECUTABLE).unwrap_or_default();
    let prog_lower = prog_id.to_ascii_lowercase();
    let exe_lower = exe.to_ascii_lowercase();

    let cur_prefix_dot = format!("{}.", current_identity().prog_id_prefix.to_ascii_lowercase());
    if prog_lower.starts_with(&cur_prefix_dot) {
        return Some(AH_ID.to_string());
    }
    if prog_lower == "compressedfolder"
        || prog_lower == "cabfolder"
        || prog_lower == "windows.compressedarchive"
        || exe_lower.ends_with(r"\explorer.exe")
    {
        return managers.iter().find(|m| m.id == "explorer").map(|m| m.id.clone());
    }

    // Exact path match first
    for m in managers {
        if !m.exe_path.is_empty() && exe_lower == m.exe_path.to_ascii_lowercase() {
            return Some(m.id.clone());
        }
    }
    // Exe basename match (covers MSIX/WindowsApps shims or alternate install locations)
    let exe_file = Path::new(&exe_lower)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if !exe_file.is_empty() {
        for m in managers {
            let m_file = Path::new(&m.exe_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !m_file.is_empty() && m_file == exe_file {
                return Some(m.id.clone());
            }
        }
    }
    // ProgID heuristic for well-known archive managers
    for (needle, id) in [
        ("winrar", "winrar"),
        ("7-zip", "7zip"),
        ("peazip", "peazip"),
        ("nanazip", "nanazip"),
        ("bandizip", "bandizip"),
        ("winzip", "winzip"),
        ("breezip", "breezip"),
    ] {
        if prog_lower.contains(needle) {
            return managers.iter().find(|m| m.id == id).map(|m| m.id.clone());
        }
    }
    None
}

pub fn has_protected_user_choice(ext: &str) -> bool {
    let uc = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{ext}\UserChoice"
    );
    if reg_read_string(HKEY_CURRENT_USER, &uc, Some("Hash"), KEY_READ).is_some()
        && reg_read_string(HKEY_CURRENT_USER, &uc, Some("ProgId"), KEY_READ).is_some()
    {
        return true;
    }
    // Windows 11 24H2+ also stores protected defaults under UserChoiceLatest.
    let ucl = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{ext}\UserChoiceLatest"
    );
    let ucl_prog = format!(r"{ucl}\ProgId");
    reg_read_string(HKEY_CURRENT_USER, &ucl, Some("Hash"), KEY_READ).is_some()
        && reg_read_string(HKEY_CURRENT_USER, &ucl_prog, Some("ProgId"), KEY_READ).is_some()
}

/// Returns true when Windows will require confirmation in Settings instead of honoring a direct
/// `HKCU\Software\Classes\<ext>` write (either a protected `UserChoice`/`UserChoiceLatest` exists
/// or multiple competing handlers are registered in `OpenWithProgids`).
pub fn ext_requires_settings(ext: &str) -> bool {
    if has_protected_user_choice(ext) {
        return true;
    }
    let mut handlers: HashSet<String> = HashSet::new();
    let fe_ow = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{ext}\OpenWithProgids"
    );
    for name in reg_enum_value_names(HKEY_CURRENT_USER, &fe_ow, KEY_READ) {
        handlers.insert(name.to_ascii_lowercase());
    }
    let cu_ow = format!(r"Software\Classes\{ext}\OpenWithProgids");
    for name in reg_enum_value_names(HKEY_CURRENT_USER, &cu_ow, KEY_READ) {
        handlers.insert(name.to_ascii_lowercase());
    }
    let lm_ow = format!(r"Software\Classes\{ext}\OpenWithProgids");
    for name in reg_enum_value_names(HKEY_LOCAL_MACHINE, &lm_ow, KEY_READ | KEY_WOW64_64KEY) {
        handlers.insert(name.to_ascii_lowercase());
    }
    let lm_ext = format!(r"Software\Classes\{ext}");
    if let Some(def) = reg_read_string(HKEY_LOCAL_MACHINE, &lm_ext, None, KEY_READ | KEY_WOW64_64KEY)
    {
        let trimmed = def.trim();
        if !trimmed.is_empty() {
            handlers.insert(trimmed.to_ascii_lowercase());
        }
    }
    handlers.len() > 1
}

/// Attempts a direct `HKCU\Software\Classes\<ext>` write and verifies Windows actually resolves
/// the extension to `manager`. Restores the previous value if Windows ignores the override.
fn try_apply_hkcu_direct(ext: &str, prog_id: &str, manager: &ArchiveManager) -> Result<bool, String> {
    let ext_key = format!(r"Software\Classes\{ext}");
    let prev = reg_read_string(HKEY_CURRENT_USER, &ext_key, None, KEY_READ);
    reg_write_sz(HKEY_CURRENT_USER, &ext_key, None, prog_id)?;
    notify_assoc_changed();
    if query_os_default_manager_id(ext, std::slice::from_ref(manager)).as_deref()
        == Some(manager.id.as_str())
    {
        return Ok(true);
    }
    match prev {
        Some(old) => {
            let _ = reg_write_sz(HKEY_CURRENT_USER, &ext_key, None, &old);
        }
        None => {
            reg_delete_value(HKEY_CURRENT_USER, &ext_key, None);
        }
    }
    notify_assoc_changed();
    Ok(false)
}

pub enum ApplyOutcome {
    Applied(String),
    OpenedSystemUi(String),
    Failed(String),
}

fn find_registered_app(
    hint: Option<&str>,
    name: &str,
    exe_path: &str,
) -> (Option<String>, bool, Option<String>) {
    let hint_lower = hint.map(|s| s.to_ascii_lowercase());
    let name_lower = name.to_ascii_lowercase();
    let stem_lower = Path::new(exe_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    for (hive, is_user, flags) in [
        (HKEY_CURRENT_USER, true, KEY_READ),
        (HKEY_LOCAL_MACHINE, false, KEY_READ | KEY_WOW64_64KEY),
        (HKEY_LOCAL_MACHINE, false, KEY_READ | KEY_WOW64_32KEY),
    ] {
        let entries = reg_enum_string_values(hive, r"Software\RegisteredApplications", flags);
        // Exact hint match first
        if let Some(ref hl) = hint_lower {
            if let Some((val_name, caps_path)) = entries.iter().find(|(k, _)| k.to_ascii_lowercase() == *hl) {
                return (Some(val_name.clone()), is_user, Some(caps_path.clone()));
            }
        }
        // Fallback: substring match on value name or capabilities path
        for (val_name, caps_path) in entries {
            let kl = val_name.to_ascii_lowercase();
            let vl = caps_path.to_ascii_lowercase();
            let match_name = !name_lower.is_empty() && (kl == name_lower || vl.contains(&format!(r"\{name_lower}\")));
            let match_stem = stem_lower.len() >= 4 && (kl == stem_lower || vl.contains(&format!(r"\{stem_lower}\")));
            if match_name || match_stem {
                return (Some(val_name), is_user, Some(caps_path));
            }
        }
    }
    (None, false, None)
}

fn reg_enum_string_values(
    hive: HKEY,
    subkey: &str,
    flags: windows::Win32::System::Registry::REG_SAM_FLAGS,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    unsafe {
        let mut hkey = HKEY::default();
        let wide_sub = HSTRING::from(subkey);
        if RegOpenKeyExW(hive, &wide_sub, Some(0), flags, &mut hkey) != ERROR_SUCCESS {
            return out;
        }
        let mut idx = 0u32;
        let mut name_buf = [0u16; 256];
        let mut data_buf = [0u8; 2048];
        loop {
            let mut name_len = name_buf.len() as u32;
            let mut data_len = data_buf.len() as u32;
            let mut val_type = 0u32;
            let status = RegEnumValueW(
                hkey,
                idx,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut val_type),
                Some(data_buf.as_mut_ptr()),
                Some(&mut data_len),
            );
            if status != ERROR_SUCCESS {
                break;
            }
            idx += 1;
            if val_type != REG_SZ.0 {
                continue;
            }
            let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            let u16s: Vec<u16> = data_buf[..data_len as usize]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let end = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
            let val = String::from_utf16_lossy(&u16s[..end]);
            out.push((name, val));
        }
        let _ = RegCloseKey(hkey);
    }
    out
}

fn find_manager_prog_id(manager: &ArchiveManager, ext: &str) -> Option<String> {
    if manager.is_ah {
        return Some(ah_prog_id(ext));
    }
    let caps = manager.reg_caps_path.as_deref()?;
    let fa_key = format!(r"{caps}\FileAssociations");
    let (hive, flags) = if manager.reg_app_is_user {
        (HKEY_CURRENT_USER, KEY_READ)
    } else {
        (HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_64KEY)
    };
    reg_read_string(hive, &fa_key, Some(ext), flags)
}

fn uri_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn apply_extension_default(ext: &str, manager: &ArchiveManager) -> ApplyOutcome {
    if manager.is_ah {
        match inspect_registration_state() {
            RegistrationState::ConflictOther { .. } => {
                return ApplyOutcome::Failed(
                    "AH is registered to another copy — resolve the banner above first.".to_string(),
                );
            }
            RegistrationState::Unregistered {
                current_mode: crate::updater::InstallMode::Portable,
                ..
            } => {
                return ApplyOutcome::Failed(
                    "Portable mode: click 'Register Portable' above first.".to_string(),
                );
            }
            RegistrationState::Unregistered {
                current_mode: crate::updater::InstallMode::Installed,
                ..
            } => {
                if let Err(e) = register_archive_helper_hkcu() {
                    return ApplyOutcome::Failed(e);
                }
            }
            RegistrationState::RegisteredCurrent { .. } => {}
        }
    }

    // Only attempt a direct HKCU ProgID write when Windows won't ignore it,
    // and verify via AssocQueryStringW that Windows actually accepted the change.
    if !ext_requires_settings(ext) {
        if let Some(prog_id) = find_manager_prog_id(manager, ext) {
            match try_apply_hkcu_direct(ext, &prog_id, manager) {
                Ok(true) => {
                    return ApplyOutcome::Applied(format!("Set {ext} default to {}", manager.name));
                }
                Ok(false) => {}
                Err(e) => return ApplyOutcome::Failed(e),
            }
        }
    }

    // Protected UserChoice or competing handlers (Win11 returns Unknown / OpenWith.exe):
    // open Windows Default Apps deep-linked to the app when registered.
    if manager.reg_app_name.is_some() {
        open_default_apps_settings(manager.reg_app_name.as_deref(), manager.reg_app_is_user);
        ApplyOutcome::OpenedSystemUi(format!(
            "Windows requires confirming {ext} in Settings — opened {} page",
            manager.name
        ))
    } else {
        open_default_apps_settings(None, false);
        ApplyOutcome::OpenedSystemUi(format!(
            "Opened Default Apps — search {ext} and pick {} (not registered in Windows)",
            manager.name
        ))
    }
}

pub fn apply_all_to_manager(manager: &ArchiveManager) -> ApplyOutcome {
    if manager.is_ah {
        match inspect_registration_state() {
            RegistrationState::ConflictOther { .. } => {
                return ApplyOutcome::Failed(
                    "AH is registered to another copy — resolve the banner above first.".to_string(),
                );
            }
            RegistrationState::Unregistered {
                current_mode: crate::updater::InstallMode::Portable,
                ..
            } => {
                return ApplyOutcome::Failed(
                    "Portable mode: click 'Register Portable' above first.".to_string(),
                );
            }
            RegistrationState::Unregistered {
                current_mode: crate::updater::InstallMode::Installed,
                ..
            } => {
                if let Err(e) = register_archive_helper_hkcu() {
                    return ApplyOutcome::Failed(e);
                }
            }
            RegistrationState::RegisteredCurrent { .. } => {}
        }
        let mut direct_count = 0usize;
        let mut settings_count = 0usize;
        for spec in ALL_EXTENSIONS {
            if !ext_requires_settings(spec.ext) {
                let prog_id = ah_prog_id(spec.ext);
                if matches!(try_apply_hkcu_direct(spec.ext, &prog_id, manager), Ok(true)) {
                    direct_count += 1;
                    continue;
                }
            }
            settings_count += 1;
        }
        if settings_count > 0 {
            let ident = current_identity();
            open_default_apps_settings(Some(ident.app_name), true);
            if direct_count > 0 {
                ApplyOutcome::OpenedSystemUi(format!(
                    "Applied {direct_count} directly; opened Settings for {settings_count} extension(s)"
                ))
            } else {
                ApplyOutcome::OpenedSystemUi(format!(
                    "Opened Windows Default Apps for {} — confirm extensions there",
                    ident.display_name
                ))
            }
        } else {
            ApplyOutcome::Applied(format!(
                "Set all {direct_count} extensions to {}",
                current_identity().display_name
            ))
        }
    } else if manager.reg_app_name.is_some() {
        open_default_apps_settings(manager.reg_app_name.as_deref(), manager.reg_app_is_user);
        ApplyOutcome::OpenedSystemUi(format!(
            "Opened Windows Default Apps for {}",
            manager.name
        ))
    } else {
        open_default_apps_settings(None, false);
        ApplyOutcome::OpenedSystemUi(format!(
            "Opened Default Apps — {} is not registered in Windows app list",
            manager.name
        ))
    }
}

pub fn open_default_apps_settings(reg_app: Option<&str>, is_user_registered: bool) {
    let uri = match (reg_app, is_user_registered) {
        (Some(name), true) => {
            format!("ms-settings:defaultapps?registeredAppUser={}", uri_encode_component(name))
        }
        (Some(name), false) => {
            format!("ms-settings:defaultapps?registeredAppMachine={}", uri_encode_component(name))
        }
        _ => "ms-settings:defaultapps".to_string(),
    };
    let uri_w = HSTRING::from(uri);
    unsafe {
        let _ = ShellExecuteW(None, None, &uri_w, None, None, SW_SHOWNORMAL);
    }
}

pub fn launch_with_manager(exe_path: &str, files: &[PathBuf]) -> Result<(), String> {
    if exe_path.is_empty() || !Path::new(exe_path).exists() {
        return Err("Configured archive manager executable was not found".to_string());
    }
    let mut cmd = std::process::Command::new(exe_path);
    for f in files {
        cmd.arg(f);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to launch {}: {e}", exe_path))
}

pub fn open_in_file_manager(folder: &Path) {
    let target = HSTRING::from(folder.as_os_str());
    let verb = HSTRING::from("open");
    unsafe {
        let _ = ShellExecuteW(None, &verb, &target, None, None, SW_SHOWNORMAL);
    }
}

pub fn resolve_desired_manager<'a>(
    managers: &'a [ArchiveManager],
    desired_id: Option<&str>,
) -> Option<&'a ArchiveManager> {
    if let Some(id) = desired_id {
        if let Some(m) = managers.iter().find(|m| !m.is_ah && m.id == id) {
            return Some(m);
        }
    }
    // Fallback to the first detected non-AH, non-Explorer manager, then Explorer.
    managers
        .iter()
        .find(|m| !m.is_ah && m.id != "explorer")
        .or_else(|| managers.iter().find(|m| !m.is_ah))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_command_exe_and_shorten() {
        assert_eq!(
            parse_command_exe(r#""C:\Users\a\AppData\Local\ArchiveHelper\ArchiveHelper.exe" "%1""#),
            r"C:\Users\a\AppData\Local\ArchiveHelper\ArchiveHelper.exe"
        );
        assert_eq!(
            parse_command_exe(r"C:\Tools\ArchiveHelper.exe %1"),
            r"C:\Tools\ArchiveHelper.exe"
        );
        assert_eq!(shorten_path_middle(r"C:\short.exe", 40), r"C:\short.exe");
        let long_p = r"C:\Users\someone\Downloads\portable\ArchiveHelper\ArchiveHelper.exe";
        let short = shorten_path_middle(long_p, 36);
        assert!(short.contains("..."));
        assert!(short.chars().count() <= 36);
    }

    #[test]
    fn test_uri_encode_component() {
        assert_eq!(uri_encode_component("File Explorer"), "File%20Explorer");
        assert_eq!(uri_encode_component("WinRAR"), "WinRAR");
        assert_eq!(uri_encode_component("7-Zip"), "7-Zip");
    }
}
