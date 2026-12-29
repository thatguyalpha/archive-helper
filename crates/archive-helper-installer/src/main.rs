#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod chrome;
mod payload;
mod render;
mod svg_path;

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, GetMonitorInfoW, InvalidateRect,
    MonitorFromPoint, UpdateWindow, HBRUSH, MONITORINFO, MONITOR_DEFAULTTOPRIMARY, PAINTSTRUCT,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow,
    DispatchMessageW, GetMessageW, GetWindowLongPtrW, LoadCursorW, PeekMessageW, PostMessageW,
    PostQuitMessage, RegisterClassExW, SendMessageW, SetCursor, SetWindowLongPtrW, ShowWindow,
    TranslateMessage, CW_USEDEFAULT, GWLP_USERDATA, HICON, ICON_BIG, ICON_SMALL, IDC_ARROW,
    IDC_HAND, LR_DEFAULTCOLOR, MSG, PM_REMOVE, SW_SHOW, WM_ACTIVATE, WM_APP, WM_CAPTURECHANGED,
    WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCACTIVATE, WM_NCHITTEST, WM_NCMOUSEMOVE, WM_PAINT, WM_QUIT, WM_SETCURSOR, WM_SETICON,
    WM_SIZE, WNDCLASSEXW, WS_CAPTION, WS_EX_APPWINDOW, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};
use windows_core::w;

use render::{
    ease_in_out_cubic, ease_out_back, ease_out_cubic, pt_in_rect, HitTarget, Renderer, Screen,
    UiState, BTN_DEFAULT_APPS_RECT, BTN_DONE_CLOSE_RECT, BTN_DONE_OPEN_RECT, BTN_ERROR_CLOSE_RECT,
    BTN_INSTALL_RECT, BTN_UNINST_CANCEL_RECT, BTN_UNINST_CLOSE_RECT, BTN_UNINST_CONFIRM_RECT,
    DONE_UNLOCK_SECS, WIN_HEIGHT, WIN_WIDTH,
};

const ICON_ICO: &[u8] = include_bytes!("../../archive-helper-gui/icons/icon.ico");
const VERSION: &str = env!("CARGO_PKG_VERSION");

const WM_APP_EVENT: u32 = WM_APP + 1;

#[derive(Debug, PartialEq, Eq)]
enum LaunchMode {
    InstallGui,
    InstallSilent,
    UninstallGui,
    Pack { src_exe: PathBuf, out_setup_exe: PathBuf },
}

enum WorkerEvent {
    Progress { ratio: f32, bytes_done: u64, bytes_total: u64 },
    InstallDone,
    InstallError(String),
    UninstallDone,
    UninstallError(String),
}

struct AppController {
    hwnd: HWND,
    bg_brush: HBRUSH,
    icon_small: Option<HICON>,
    icon_big: Option<HICON>,
    renderer: Renderer,
    state: UiState,
    inst_dir: PathBuf,
    setup_exe: PathBuf,
    self_delete_on_exit: bool,
    event_rx: Receiver<WorkerEvent>,
    event_tx: mpsc::Sender<WorkerEvent>,
    tracking_mouse: bool,
    chrome: chrome::ChromeState,
    last_tick: Instant,
}

fn parse_launch_mode(args: &[String], exe_name: &str) -> LaunchMode {
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--pack" => {
                if let (Some(src), Some(out)) = (args.get(i + 1), args.get(i + 2)) {
                    return LaunchMode::Pack {
                        src_exe: PathBuf::from(src),
                        out_setup_exe: PathBuf::from(out),
                    };
                }
            }
            arg if arg.eq_ignore_ascii_case("/S") || arg.eq_ignore_ascii_case("--silent") => {
                return LaunchMode::InstallSilent;
            }
            arg if arg.eq_ignore_ascii_case("--uninstall")
                || arg.eq_ignore_ascii_case("/uninstall") =>
            {
                return LaunchMode::UninstallGui;
            }
            _ => {}
        }
        i += 1;
    }

    if exe_name.eq_ignore_ascii_case("uninstall.exe") {
        return LaunchMode::UninstallGui;
    }
    LaunchMode::InstallGui
}

fn perform_install<F>(setup_exe: &PathBuf, inst_dir: &PathBuf, mut on_progress: F) -> Result<(), String>
where
    F: FnMut(f32, u64, u64),
{
    let exe_dest = inst_dir.join("ArchiveHelper.exe");
    let uninst_dest = inst_dir.join("uninstall.exe");

    let trailer = payload::read_trailer(setup_exe)
        .ok_or_else(|| "Installer payload is missing or corrupted.".to_string())?;
    let total = trailer.raw_len;
    on_progress(0.02, 0, total);

    std::fs::create_dir_all(inst_dir)
        .map_err(|e| format!("Failed creating install folder: {e}"))?;
    actions::wait_and_delete_old_exe(&exe_dest);

    payload::extract_payload(setup_exe, &exe_dest, |written, raw_len| {
        let frac = if raw_len > 0 {
            written as f32 / raw_len as f32
        } else {
            1.0
        };
        on_progress(0.02 + frac * 0.78, written, raw_len);
    })?;

    on_progress(0.84, total, total);
    payload::write_stub_to(setup_exe, &uninst_dest)?;

    on_progress(0.90, total, total);
    actions::create_start_menu_shortcut(&exe_dest, inst_dir)?;

    on_progress(0.95, total, total);
    actions::register_hkcu(inst_dir, VERSION)?;

    on_progress(1.0, total, total);
    Ok(())
}

const RING_TWEEN_SECS: f32 = 0.42;

fn ring_target_y_for(screen: Screen) -> f32 {
    match screen {
        Screen::Setup => 68.0,
        Screen::Installing => 88.0,
        Screen::Installed => 60.0,
        Screen::UninstallConfirm => 60.0,
        Screen::Uninstalling => 72.0,
        Screen::Uninstalled => 64.0,
        Screen::Error => 60.0,
    }
}

impl AppController {
    fn set_screen(&mut self, screen: Screen) {
        self.state.screen = screen;
        self.state.ring_start_y = self.state.ring_y;
        self.state.ring_target_y = ring_target_y_for(screen);
        self.state.ring_tween_elapsed = 0.0;
    }

    fn request_repaint(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn hit_test(&self, x: f32, y: f32) -> HitTarget {
        match self.state.screen {
            Screen::Setup => {
                if pt_in_rect(&BTN_INSTALL_RECT, x, y) {
                    HitTarget::BtnInstall
                } else if pt_in_rect(&self.state.path_rect, x, y) {
                    HitTarget::PathRow
                } else {
                    HitTarget::None
                }
            }
            Screen::Installed => {
                let unlocked = self.state.unlock_elapsed >= DONE_UNLOCK_SECS;
                if pt_in_rect(&BTN_DEFAULT_APPS_RECT, x, y) {
                    HitTarget::BtnDefaultApps
                } else if unlocked && pt_in_rect(&BTN_DONE_CLOSE_RECT, x, y) {
                    HitTarget::BtnDoneClose
                } else if unlocked && pt_in_rect(&BTN_DONE_OPEN_RECT, x, y) {
                    HitTarget::BtnDoneOpen
                } else {
                    HitTarget::None
                }
            }
            Screen::UninstallConfirm => {
                if pt_in_rect(&self.state.chk_rect, x, y) {
                    HitTarget::ChkDeleteSettings
                } else if pt_in_rect(&BTN_UNINST_CANCEL_RECT, x, y) {
                    HitTarget::BtnUninstallCancel
                } else if pt_in_rect(&BTN_UNINST_CONFIRM_RECT, x, y) {
                    HitTarget::BtnUninstallConfirm
                } else {
                    HitTarget::None
                }
            }
            Screen::Uninstalled => {
                if pt_in_rect(&BTN_UNINST_CLOSE_RECT, x, y) {
                    HitTarget::BtnUninstalledClose
                } else {
                    HitTarget::None
                }
            }
            Screen::Error => {
                if pt_in_rect(&BTN_ERROR_CLOSE_RECT, x, y) {
                    HitTarget::BtnErrorClose
                } else {
                    HitTarget::None
                }
            }
            Screen::Installing | Screen::Uninstalling => HitTarget::None,
        }
    }

    fn needs_anim(&self) -> bool {
        matches!(self.state.screen, Screen::Installing | Screen::Uninstalling)
            || (self.state.target_ratio - self.state.anim_ratio).abs() > 0.002
            || (self.state.ring_target_y - self.state.ring_y).abs() > 0.05
            || (self.state.screen == Screen::Installed
                && self.state.unlock_elapsed < DONE_UNLOCK_SECS)
            || (matches!(self.state.screen, Screen::Installed | Screen::Uninstalled)
                && (self.state.badge_alpha < 0.999
                    || self.state.check_reveal < 0.999
                    || self.state.badge_elapsed < 0.50))
    }

    fn sync_anim_timer(&mut self) {
        // Animation pacing is driven directly by DwmFlush() in run_gui's message loop
        // so animations run smoothly at the monitor's native refresh rate (60/120/240+ Hz)
        // instead of SetTimer's 15.625 ms tick (which rounds 16 ms up to ~32 fps).
    }

    fn paint_now(&mut self) {
        let mut state_ref = std::mem::replace(
            &mut self.state,
            UiState {
                screen: Screen::Setup,
                version: String::new(),
                display_path: String::new(),
                delete_settings: false,
                error_title: String::new(),
                error_message: String::new(),
                hover: HitTarget::None,
                active: HitTarget::None,
                target_ratio: 0.0,
                anim_ratio: 0.0,
                bytes_done: 0,
                bytes_total: 0,
                badge_alpha: 0.0,
                badge_scale: 1.0,
                badge_elapsed: 0.0,
                check_reveal: 0.0,
                icon_alpha: 1.0,
                icon_scale: 1.0,
                ring_y: 68.0,
                ring_start_y: 68.0,
                ring_target_y: 68.0,
                ring_tween_elapsed: 0.0,
                unlock_elapsed: 0.0,
                path_rect: render::rect(0.0, 0.0, 0.0, 0.0),
                chk_rect: render::rect(0.0, 0.0, 0.0, 0.0),
                chk_box_rect: render::rect(0.0, 0.0, 0.0, 0.0),
            },
        );
        self.renderer.paint(&mut state_ref, &self.chrome);
        self.state = state_ref;
    }

    fn tick_animations(&mut self) {
        let now = Instant::now();
        let dt = now
            .saturating_duration_since(self.last_tick)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        self.last_tick = now;

        let lerp = 1.0 - (-dt * 18.0).exp();
        self.state.anim_ratio += (self.state.target_ratio - self.state.anim_ratio) * lerp;
        if (self.state.target_ratio - self.state.anim_ratio).abs() < 0.002 {
            self.state.anim_ratio = self.state.target_ratio;
        }

        if (self.state.ring_target_y - self.state.ring_y).abs() > 0.05 {
            self.state.ring_tween_elapsed += dt;
            let p = ease_in_out_cubic((self.state.ring_tween_elapsed / RING_TWEEN_SECS).clamp(0.0, 1.0));
            self.state.ring_y =
                self.state.ring_start_y + (self.state.ring_target_y - self.state.ring_start_y) * p;
            if p >= 0.999 {
                self.state.ring_y = self.state.ring_target_y;
            }
        } else {
            self.state.ring_y = self.state.ring_target_y;
        }

        if matches!(self.state.screen, Screen::Installed | Screen::Uninstalled) {
            self.state.badge_elapsed += dt;
            let be = self.state.badge_elapsed;
            self.state.badge_alpha = ease_out_cubic((be / 0.24).clamp(0.0, 1.0));
            self.state.badge_scale = 0.78 + 0.22 * ease_out_back((be / 0.34).clamp(0.0, 1.0));
            self.state.icon_alpha = 1.0 - ease_out_cubic((be / 0.20).clamp(0.0, 1.0));
            self.state.icon_scale = 1.0 - 0.12 * ease_out_cubic((be / 0.22).clamp(0.0, 1.0));
            // Smooth ease_in_out_cubic left-to-corner-to-right checkmark draw over 0.42s
            self.state.check_reveal = ease_in_out_cubic(((be - 0.06) / 0.42).clamp(0.0, 1.0));
        }
        if self.state.screen == Screen::Installed && self.state.unlock_elapsed < DONE_UNLOCK_SECS {
            self.state.unlock_elapsed = (self.state.unlock_elapsed + dt).min(DONE_UNLOCK_SECS);
        }

        self.paint_now();
    }

    fn drain_events(&mut self) {
        let mut received = false;
        while let Ok(evt) = self.event_rx.try_recv() {
            received = true;
            match evt {
                WorkerEvent::Progress {
                    ratio,
                    bytes_done,
                    bytes_total,
                } => {
                    self.state.target_ratio = ratio.clamp(0.0, 1.0);
                    if bytes_total > 0 {
                        self.state.bytes_done = bytes_done;
                        self.state.bytes_total = bytes_total;
                    }
                }
                WorkerEvent::InstallDone => {
                    self.state.target_ratio = 1.0;
                    self.state.anim_ratio = 1.0;
                    self.set_screen(Screen::Installed);
                    self.state.hover = HitTarget::None;
                    self.state.active = HitTarget::None;
                    self.state.badge_elapsed = 0.0;
                    self.state.badge_alpha = 0.0;
                    self.state.badge_scale = 0.78;
                    self.state.check_reveal = 0.0;
                    self.state.unlock_elapsed = 0.0;
                    self.last_tick = Instant::now();
                }
                WorkerEvent::InstallError(msg) => {
                    self.set_screen(Screen::Error);
                    self.state.error_title = "install failed".to_string();
                    self.state.error_message = msg;
                    self.state.hover = HitTarget::None;
                    self.state.active = HitTarget::None;
                }
                WorkerEvent::UninstallDone => {
                    self.self_delete_on_exit = true;
                    self.state.target_ratio = 1.0;
                    self.state.anim_ratio = 1.0;
                    self.set_screen(Screen::Uninstalled);
                    self.state.hover = HitTarget::None;
                    self.state.active = HitTarget::None;
                    self.state.badge_elapsed = 0.0;
                    self.state.badge_alpha = 0.0;
                    self.state.badge_scale = 0.78;
                    self.state.check_reveal = 0.0;
                    self.last_tick = Instant::now();
                }
                WorkerEvent::UninstallError(msg) => {
                    self.set_screen(Screen::Error);
                    self.state.error_title = "uninstall failed".to_string();
                    self.state.error_message = msg;
                    self.state.hover = HitTarget::None;
                    self.state.active = HitTarget::None;
                }
            }
        }
        if received {
            self.sync_anim_timer();
            self.request_repaint();
        }
    }

    fn start_install(&mut self) {
        self.set_screen(Screen::Installing);
        self.state.hover = HitTarget::None;
        self.state.active = HitTarget::None;
        self.state.target_ratio = 0.0;
        self.state.anim_ratio = 0.0;
        self.state.bytes_done = 0;
        self.state.bytes_total = payload::read_trailer(&self.setup_exe)
            .map(|t| t.raw_len)
            .unwrap_or(0);
        self.last_tick = Instant::now();
        self.sync_anim_timer();
        self.request_repaint();

        let tx = self.event_tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let setup_exe = self.setup_exe.clone();
        let inst_dir = self.inst_dir.clone();

        std::thread::spawn(move || {
            let res = perform_install(&setup_exe, &inst_dir, |ratio, done, total| {
                let _ = tx.send(WorkerEvent::Progress {
                    ratio,
                    bytes_done: done,
                    bytes_total: total,
                });
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_EVENT, WPARAM(0), LPARAM(0));
                }
            });
            match res {
                Ok(()) => {
                    let _ = tx.send(WorkerEvent::InstallDone);
                }
                Err(msg) => {
                    let _ = tx.send(WorkerEvent::InstallError(msg));
                }
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_EVENT, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn start_uninstall(&mut self) {
        self.set_screen(Screen::Uninstalling);
        self.state.hover = HitTarget::None;
        self.state.active = HitTarget::None;
        self.state.target_ratio = 0.0;
        self.state.anim_ratio = 0.0;
        self.last_tick = Instant::now();
        self.sync_anim_timer();
        self.request_repaint();

        let tx = self.event_tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let inst_dir = self.inst_dir.clone();
        let delete_settings = self.state.delete_settings;

        std::thread::spawn(move || {
            let res = actions::uninstall_hkcu_and_files(&inst_dir, delete_settings, |ratio| {
                let _ = tx.send(WorkerEvent::Progress {
                    ratio,
                    bytes_done: 0,
                    bytes_total: 0,
                });
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_EVENT, WPARAM(0), LPARAM(0));
                }
            });
            match res {
                Ok(()) => {
                    let _ = tx.send(WorkerEvent::UninstallDone);
                }
                Err(msg) => {
                    let _ = tx.send(WorkerEvent::UninstallError(msg));
                }
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_EVENT, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn handle_click(&mut self, target: HitTarget) -> bool {
        match target {
            HitTarget::PathRow => {
                if let Some(picked) = rfd::FileDialog::new()
                    .set_directory(&self.inst_dir)
                    .set_title("Choose install folder")
                    .pick_folder()
                {
                    let normalized = actions::normalize_picked_install_dir(&picked);
                    self.state.display_path = actions::display_path(&normalized);
                    self.inst_dir = normalized;
                    self.request_repaint();
                }
                false
            }
            HitTarget::BtnInstall => {
                self.start_install();
                false
            }
            HitTarget::BtnDefaultApps => {
                // Unlock close/open immediately once the user clicks "open default apps".
                self.state.unlock_elapsed = DONE_UNLOCK_SECS;
                self.sync_anim_timer();
                self.request_repaint();
                actions::open_default_apps();
                false
            }
            HitTarget::BtnDoneOpen => {
                let exe = self.inst_dir.join("ArchiveHelper.exe");
                if let Err(err) = actions::launch_app_focused(&exe) {
                    self.set_screen(Screen::Error);
                    self.state.error_title = "launch failed".to_string();
                    self.state.error_message = err;
                    self.sync_anim_timer();
                    self.request_repaint();
                    return false;
                }
                true
            }
            HitTarget::BtnDoneClose
            | HitTarget::BtnUninstallCancel
            | HitTarget::BtnUninstalledClose
            | HitTarget::BtnErrorClose => true,
            HitTarget::ChkDeleteSettings => {
                self.state.delete_settings = !self.state.delete_settings;
                self.request_repaint();
                false
            }
            HitTarget::BtnUninstallConfirm => {
                self.start_uninstall();
                false
            }
            HitTarget::None => false,
        }
    }
}

fn load_ico_pair(bytes: &[u8]) -> (Option<HICON>, Option<HICON>) {
    if bytes.len() < 6 {
        return (None, None);
    }
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    let mut best_16: Option<(usize, usize, u16)> = None;
    let mut best_32: Option<(usize, usize, u16)> = None;
    for i in 0..count {
        let off = 6 + i * 16;
        if off + 16 > bytes.len() {
            break;
        }
        let w = if bytes[off] == 0 { 256 } else { bytes[off] as i32 };
        let bpp = u16::from_le_bytes([bytes[off + 6], bytes[off + 7]]);
        let size =
            u32::from_le_bytes([bytes[off + 8], bytes[off + 9], bytes[off + 10], bytes[off + 11]])
                as usize;
        let data_off = u32::from_le_bytes([
            bytes[off + 12],
            bytes[off + 13],
            bytes[off + 14],
            bytes[off + 15],
        ]) as usize;
        if data_off + size > bytes.len() {
            continue;
        }
        if w == 16 && best_16.is_none_or(|(_, _, b)| bpp >= b) {
            best_16 = Some((data_off, size, bpp));
        }
        if w == 32 && best_32.is_none_or(|(_, _, b)| bpp >= b) {
            best_32 = Some((data_off, size, bpp));
        }
    }
    let create = |entry: Option<(usize, usize, u16)>, sz: i32| -> Option<HICON> {
        let (off, len, _) = entry?;
        unsafe {
            CreateIconFromResourceEx(
                &bytes[off..off + len],
                true,
                0x0003_0000,
                sz,
                sz,
                LR_DEFAULTCOLOR,
            )
            .ok()
        }
    };
    (create(best_16, 16), create(best_32, 32))
}

fn px_to_dip(hwnd: HWND, px: i32) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
    px as f32 / scale
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(res) = chrome::handle_pre_init_nc_message(hwnd, umsg, wparam, lparam) {
        if umsg == WM_NCACTIVATE {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<AppController>;
            if !ptr.is_null() {
                if let Ok(mut ctrl) = (*ptr).try_borrow_mut() {
                    ctrl.chrome.is_active = wparam.0 != 0;
                    ctrl.request_repaint();
                }
            }
        }
        return res;
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<AppController>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, umsg, wparam, lparam);
    }
    let cell = &*ptr;

    match umsg {
        WM_NCHITTEST => {
            if let Some(res) = chrome::handle_nchittest(hwnd, lparam, WIN_WIDTH) {
                return res;
            }
            DefWindowProcW(hwnd, umsg, wparam, lparam)
        }
        WM_ACTIVATE => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.chrome.is_active = (wparam.0 & 0xFFFF) != 0;
                ctrl.request_repaint();
            }
            LRESULT(0)
        }
        WM_NCMOUSEMOVE => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                if ctrl.chrome.handle_nc_mouse_move() {
                    ctrl.request_repaint();
                }
            }
            DefWindowProcW(hwnd, umsg, wparam, lparam)
        }
        WM_CAPTURECHANGED => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                if ctrl.chrome.handle_capture_changed() {
                    ctrl.request_repaint();
                }
            }
            DefWindowProcW(hwnd, umsg, wparam, lparam)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.paint_now();
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_SIZE => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.renderer.resize();
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == 1 {
                let show_hand = cell.try_borrow().is_ok_and(|c| {
                    c.chrome.hover == chrome::ChromeHit::None && c.state.hover != HitTarget::None
                });
                let cursor_id = if show_hand { IDC_HAND } else { IDC_ARROW };
                if let Ok(cursor) = LoadCursorW(None, cursor_id) {
                    SetCursor(Some(cursor));
                }
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, umsg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let raw_x = px_to_dip(hwnd, (lparam.0 & 0xFFFF) as i16 as i32);
            let raw_y = px_to_dip(hwnd, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                if !ctrl.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    ctrl.tracking_mouse = true;
                }
                let (consumed, chrome_changed) =
                    ctrl.chrome.handle_mouse_move(hwnd, raw_x, raw_y, WIN_WIDTH);
                if consumed || raw_y < chrome::TITLEBAR_HEIGHT {
                    let inner_changed = ctrl.state.hover != HitTarget::None;
                    ctrl.state.hover = HitTarget::None;
                    if chrome_changed || inner_changed {
                        ctrl.request_repaint();
                    }
                } else {
                    let hit = ctrl.hit_test(raw_x, raw_y - chrome::TITLEBAR_HEIGHT);
                    if chrome_changed || hit != ctrl.state.hover {
                        ctrl.state.hover = hit;
                        ctrl.request_repaint();
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.tracking_mouse = false;
                let mut repaint = ctrl.chrome.handle_mouse_leave();
                if ctrl.state.hover != HitTarget::None {
                    ctrl.state.hover = HitTarget::None;
                    repaint = true;
                }
                if repaint {
                    ctrl.request_repaint();
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let raw_x = px_to_dip(hwnd, (lparam.0 & 0xFFFF) as i16 as i32);
            let raw_y = px_to_dip(hwnd, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                if ctrl.chrome.handle_lbutton_down(hwnd, raw_x, raw_y, WIN_WIDTH)
                    || raw_y < chrome::TITLEBAR_HEIGHT
                {
                    return LRESULT(0);
                }
                let hit = ctrl.hit_test(raw_x, raw_y - chrome::TITLEBAR_HEIGHT);
                if hit != HitTarget::None {
                    ctrl.state.active = hit;
                    SetCapture(hwnd);
                    ctrl.request_repaint();
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let raw_x = px_to_dip(hwnd, (lparam.0 & 0xFFFF) as i16 as i32);
            let raw_y = px_to_dip(hwnd, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
            let chrome_action = if let Ok(mut ctrl) = cell.try_borrow_mut() {
                let (consumed, action) =
                    ctrl.chrome.handle_lbutton_up(hwnd, raw_x, raw_y, WIN_WIDTH);
                if consumed {
                    Some(action)
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(action) = chrome_action {
                if let Some(hit) = action {
                    chrome::execute_action(hwnd, hit);
                }
                return LRESULT(0);
            }
            let clicked = if let Ok(mut ctrl) = cell.try_borrow_mut() {
                let active = ctrl.state.active;
                ctrl.state.active = HitTarget::None;
                let _ = ReleaseCapture();
                let hit = if raw_y >= chrome::TITLEBAR_HEIGHT {
                    ctrl.hit_test(raw_x, raw_y - chrome::TITLEBAR_HEIGHT)
                } else {
                    HitTarget::None
                };
                ctrl.request_repaint();
                if active != HitTarget::None && active == hit {
                    Some(active)
                } else {
                    None
                }
            } else {
                None
            };
            let should_destroy = if let Some(target) = clicked {
                if let Ok(mut ctrl) = cell.try_borrow_mut() {
                    ctrl.handle_click(target)
                } else {
                    false
                }
            } else {
                false
            };
            if should_destroy {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_EVENT => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.drain_events();
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let busy = cell.try_borrow().is_ok_and(|c| {
                matches!(c.state.screen, Screen::Installing | Screen::Uninstalling)
            });
            if busy {
                return LRESULT(0);
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            // Defer dropping AppController until run_gui's message loop exits so no
            // re-entrant borrow in wnd_proc can ever touch freed memory.
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, umsg, wparam, lparam),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let current_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ArchiveHelperSetup.exe"));
    let exe_name = current_exe
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");

    match parse_launch_mode(&args, exe_name) {
        LaunchMode::Pack {
            src_exe,
            out_setup_exe,
        } => {
            match payload::pack_installer(&current_exe, &src_exe, &out_setup_exe) {
                Ok((stub_len, comp_len, raw_len)) => {
                    println!(
                        "Packed {} (stub={} B, compressed={} B, raw={} B, total={} B)",
                        out_setup_exe.display(),
                        stub_len,
                        comp_len,
                        raw_len,
                        stub_len + comp_len + payload::TRAILER_LEN
                    );
                }
                Err(err) => {
                    eprintln!("Pack failed: {err}");
                    std::process::exit(1);
                }
            }
            return;
        }
        LaunchMode::InstallSilent => {
            let inst_dir = actions::default_install_dir();
            if let Err(err) = perform_install(&current_exe, &inst_dir, |_, _, _| {}) {
                eprintln!("Silent install failed: {err}");
                std::process::exit(1);
            }
            let exe = inst_dir.join("ArchiveHelper.exe");
            let _ = actions::launch_app_focused(&exe);
            return;
        }
        LaunchMode::InstallGui => run_gui(current_exe, false),
        LaunchMode::UninstallGui => run_gui(current_exe, true),
    }
}

fn run_gui(current_exe: PathBuf, uninstall: bool) {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let co_hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let inst_dir = if uninstall {
            current_exe
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(actions::default_install_dir)
        } else {
            actions::default_install_dir()
        };

        let hinstance = GetModuleHandleW(None).unwrap();
        let class_name = w!("ArchiveHelperSetupWindowClass");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let sys_dpi = GetDpiForSystem();
        let scale = if sys_dpi > 0 { sys_dpi as f32 / 96.0 } else { 1.0 };
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let ex_style = WS_EX_APPWINDOW;
        let win_w = (WIN_WIDTH * scale).round() as i32;
        let win_h = ((WIN_HEIGHT + chrome::TITLEBAR_HEIGHT) * scale).round() as i32;

        let mut x = CW_USEDEFAULT;
        let mut y = CW_USEDEFAULT;
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut mi).as_bool() {
            x = mi.rcWork.left + ((mi.rcWork.right - mi.rcWork.left) - win_w) / 2;
            y = mi.rcWork.top + ((mi.rcWork.bottom - mi.rcWork.top) - win_h) / 2;
        }

        let title = if uninstall {
            w!("Archive Helper Uninstall")
        } else {
            w!("Archive Helper Setup")
        };

        let bg_brush = CreateSolidBrush(COLORREF(0x00161616));
        let hwnd = CreateWindowExW(
            ex_style,
            class_name,
            title,
            style,
            x,
            y,
            win_w,
            win_h,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .expect("Failed to create installer window");

        let rounded_corners = chrome::apply_window_frame(hwnd);

        let (icon_small, icon_big) = load_ico_pair(ICON_ICO);
        if let Some(ic) = icon_small {
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(ic.0 as isize)),
            );
        }
        if let Some(ic) = icon_big {
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(ic.0 as isize)),
            );
        }

        let renderer = Renderer::new(hwnd).expect("Failed to initialize Direct2D");
        let (event_tx, event_rx) = mpsc::channel();
        let initial_screen = if uninstall {
            Screen::UninstallConfirm
        } else {
            Screen::Setup
        };
        let initial_ring_y = ring_target_y_for(initial_screen);
        let mut state = UiState {
            screen: initial_screen,
            version: VERSION.to_string(),
            display_path: actions::display_path(&inst_dir),
            delete_settings: false,
            error_title: String::new(),
            error_message: String::new(),
            hover: HitTarget::None,
            active: HitTarget::None,
            target_ratio: 0.0,
            anim_ratio: 0.0,
            bytes_done: 0,
            bytes_total: 0,
            badge_alpha: 0.0,
            badge_scale: 1.0,
            badge_elapsed: 0.0,
            check_reveal: 0.0,
            icon_alpha: 1.0,
            icon_scale: 1.0,
            ring_y: initial_ring_y,
            ring_start_y: initial_ring_y,
            ring_target_y: initial_ring_y,
            ring_tween_elapsed: RING_TWEEN_SECS,
            unlock_elapsed: 0.0,
            path_rect: render::rect(0.0, 0.0, 0.0, 0.0),
            chk_rect: render::rect(0.0, 0.0, 0.0, 0.0),
            chk_box_rect: render::rect(0.0, 0.0, 0.0, 0.0),
        };
        renderer.update_dynamic_hit_rects(&mut state);

        let controller = Box::new(RefCell::new(AppController {
            hwnd,
            bg_brush,
            icon_small,
            icon_big,
            renderer,
            state,
            inst_dir,
            setup_exe: current_exe,
            self_delete_on_exit: false,
            event_rx,
            event_tx,
            tracking_mouse: false,
            chrome: chrome::ChromeState::new(
                if uninstall {
                    "Archive Helper Uninstall"
                } else {
                    "Archive Helper Setup"
                },
                rounded_corners,
            ),
            last_tick: Instant::now(),
        }));
        let ctrl_ptr = Box::into_raw(controller);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctrl_ptr as isize);

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);

        let mut msg = MSG::default();
        'main_loop: loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'main_loop;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<AppController>;
            if ptr.is_null() {
                break;
            }
            let animating = if let Ok(mut ctrl) = (*ptr).try_borrow_mut() {
                ctrl.drain_events();
                if ctrl.needs_anim() {
                    ctrl.tick_animations();
                    true
                } else {
                    false
                }
            } else {
                false
            };

            if animating {
                let t0 = Instant::now();
                let ok = DwmFlush().is_ok();
                if !ok || t0.elapsed() < Duration::from_micros(1500) {
                    std::thread::sleep(Duration::from_millis(4));
                }
            } else if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                break;
            } else {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        // Safely reclaim controller now that all window messages have completed.
        let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let ctrl = Box::from_raw(ctrl_ptr).into_inner();
        if let Some(ic) = ctrl.icon_small {
            let _ = DestroyIcon(ic);
        }
        if let Some(ic) = ctrl.icon_big {
            let _ = DestroyIcon(ic);
        }
        let _ = DeleteObject(ctrl.bg_brush.into());
        if ctrl.self_delete_on_exit {
            actions::schedule_self_delete(&ctrl.setup_exe, &ctrl.inst_dir);
        }

        if co_hr.is_ok() {
            CoUninitialize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_launch_modes() {
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse_launch_mode(&s(&["setup.exe"]), "ArchiveHelper_0.5.0_x64-setup.exe"),
            LaunchMode::InstallGui
        );
        assert_eq!(
            parse_launch_mode(&s(&["setup.exe", "/S"]), "ArchiveHelper_0.5.0_x64-setup.exe"),
            LaunchMode::InstallSilent
        );
        assert_eq!(
            parse_launch_mode(&s(&["uninstall.exe"]), "uninstall.exe"),
            LaunchMode::UninstallGui
        );
        assert_eq!(
            parse_launch_mode(&s(&["setup.exe", "--uninstall"]), "setup.exe"),
            LaunchMode::UninstallGui
        );
        assert_eq!(
            parse_launch_mode(&s(&["stub.exe", "--pack", "a.exe", "out.exe"]), "stub.exe"),
            LaunchMode::Pack {
                src_exe: PathBuf::from("a.exe"),
                out_setup_exe: PathBuf::from("out.exe"),
            }
        );
    }
}
