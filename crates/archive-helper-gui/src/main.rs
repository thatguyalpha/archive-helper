#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod batch;
mod chrome;
mod cli;
mod default_apps_win;
mod drop_target;
mod error_log;
mod icon_cache;
mod managers;
mod passwords;
mod quick_open;
mod render;
mod settings;
mod svg_path;
mod taskbar;
mod ui_types;
mod updater;

use std::cell::RefCell;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use archive_helper_core::progress::CancellationToken;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, InvalidateRect, SetBkColor,
    SetTextColor, UpdateWindow, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, FF_DONTCARE, HBRUSH, HDC, HFONT, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint,
    GetMonitorInfoW, MONITORINFO, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{IDropTarget, OleInitialize, RegisterDragDrop};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Controls::{EM_SETSEL, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{
    GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE,
    TRACKMOUSEEVENT, VK_A, VK_CONTROL, VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::Shell::{DefSubclassProc, IsUserAnAdmin, SetWindowSubclass, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CreateIconFromResourceEx, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyWindow, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, KillTimer,
    LoadCursorW, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassExW, SendMessageW,
    SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW,
    ShowWindow, TranslateMessage, CW_USEDEFAULT, ES_AUTOHSCROLL, ES_PASSWORD, GWLP_USERDATA,
    HICON, HWND_NOTOPMOST, HWND_TOPMOST, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND,
    LR_DEFAULTCOLOR, MB_ICONERROR, MB_OK, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, WINDOW_STYLE, WM_ACTIVATE, WM_APP,
    WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_CTLCOLOREDIT, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCACTIVATE, WM_NCHITTEST,
    WM_NCMOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFONT, WM_SETICON,
    WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_EX_APPWINDOW, WS_EX_TOPMOST,
    WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP,
};
use windows_core::{w, HSTRING, PCWSTR};

use batch::{
    get_default_zip_name, make_event_sink, start_unzip_batch, start_zip_batch,
    validate_archive_name, AppEvent, EventSink,
};
use drop_target::NativeDropTarget;
use render::Renderer;
use settings::AppSettings;
use taskbar::{TaskbarProgress, TaskbarState, PROGRESS_TOTAL};
use ui_types::{
    format_bytes, operation_control_rects, password_modal_rects, portable_modal_rects, pt_in_rect,
    single_zip_modal_rects, DragHighlight, HitTarget, QueueItemState, UiState, BTN_ADMIN_RECT,
    BTN_ALWAYS_ON_TOP_RECT, BTN_EXIT_RECT, BTN_FOLDER_UNZIP_RECT, BTN_FOLDER_ZIP_RECT,
    BTN_SETTINGS_RECT, BTN_UNIT_MODE_RECT, BTN_UPDATE_RECT, DROP_UNZIP_RECT, DROP_ZIP_RECT,
    GLOBAL_PROGRESS_RECT, WINDOW_HEIGHT, WINDOW_WIDTH,
};
use updater::{InstallMode, UpdateStatus, UpdaterManager};

const ICON_ICO: &[u8] = include_bytes!("../icons/icon.ico");
const WM_APP_EVENT: u32 = WM_APP + 1;
const WM_APP_MODAL_SUBMIT: u32 = WM_APP + 2;
const WM_APP_MODAL_CANCEL: u32 = WM_APP + 3;
const WM_APP_PW_SUBMIT: u32 = WM_APP + 4;
const WM_APP_PW_CANCEL: u32 = WM_APP + 5;
const TIMER_ANIM: usize = 1;
const TIMER_BADGE_HIDE: usize = 2;
const TIMER_POPUP_CLOSE: usize = 3;

enum PendingUiAction {
    OpenEdit(String),
    CloseEdit,
    OpenPwEdit,
    ClosePwEdit,
    FocusPwEdit,
    SetAlwaysOnTop(bool),
    OpenSettings,
    DestroyWindow,
}

struct AppController {
    hwnd: HWND,
    edit_hwnd: Option<HWND>,
    pw_edit_hwnd: Option<HWND>,
    edit_bg_brush: HBRUSH,
    edit_font: Option<HFONT>,
    pw_edit_font: Option<HFONT>,
    bg_brush: HBRUSH,
    renderer: Renderer,
    state: UiState,
    event_rx: Receiver<AppEvent>,
    sink: EventSink,
    updater: Option<UpdaterManager>,
    cancel_token: Option<Arc<CancellationToken>>,
    tracking_mouse: bool,
    active_right_target: HitTarget,
    anim_timer_active: bool,
    taskbar: TaskbarProgress,
    chrome: chrome::ChromeState,
    icon_small: Option<HICON>,
    icon_big: Option<HICON>,
}

impl AppController {
    fn request_repaint(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn sync_anim_timer(&mut self) {
        let needs_anim = (self.state.is_operation_running && !self.state.is_paused)
            || (self.state.target_byte_ratio - self.state.anim_byte_ratio).abs() > 0.002
            || (self.state.target_file_ratio - self.state.anim_file_ratio).abs() > 0.002
            || (self.state.badge_visible && self.state.badge_alpha < 0.999)
            || (!self.state.badge_visible && self.state.badge_alpha > 0.001)
            || (self.state.popup_open && self.state.popup_alpha < 0.999)
            || (!self.state.popup_open && self.state.popup_alpha > 0.001)
            || (self.state.queue_scroll_target_y - self.state.queue_scroll_y).abs() > 0.5
            || self.state.queue_items.iter().any(|q| {
                !q.completed
                    && ((q.anim_byte_ratio - item_byte_target(q)).abs() > 0.002
                        || (q.anim_file_ratio - item_file_target(q)).abs() > 0.002)
            });

        unsafe {
            if needs_anim && !self.anim_timer_active {
                SetTimer(Some(self.hwnd), TIMER_ANIM, 16, None);
                self.anim_timer_active = true;
            } else if !needs_anim && self.anim_timer_active {
                let _ = KillTimer(Some(self.hwnd), TIMER_ANIM);
                self.anim_timer_active = false;
            }
        }
    }

    fn tick_animations(&mut self) {
        let now = Instant::now();
        let dt = now
            .saturating_duration_since(self.state.last_tick)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        self.state.last_tick = now;

        let lerp_fast = 1.0 - (-dt * 28.0).exp();
        let lerp_fade = dt / 0.25;
        let lerp_popup = dt / 0.16;
        let lerp_scroll = 1.0 - (-dt * 18.0).exp();

        self.state.anim_byte_ratio += (self.state.target_byte_ratio - self.state.anim_byte_ratio) * lerp_fast;
        self.state.anim_file_ratio += (self.state.target_file_ratio - self.state.anim_file_ratio) * lerp_fast;
        if (self.state.target_byte_ratio - self.state.anim_byte_ratio).abs() < 0.002 {
            self.state.anim_byte_ratio = self.state.target_byte_ratio;
        }
        if (self.state.target_file_ratio - self.state.anim_file_ratio).abs() < 0.002 {
            self.state.anim_file_ratio = self.state.target_file_ratio;
        }

        for q in &mut self.state.queue_items {
            if !q.completed {
                let tb = item_byte_target(q);
                let tf = item_file_target(q);
                q.anim_byte_ratio += (tb - q.anim_byte_ratio) * lerp_fast;
                q.anim_file_ratio += (tf - q.anim_file_ratio) * lerp_fast;
            }
        }

        if self.state.badge_visible {
            self.state.badge_alpha = (self.state.badge_alpha + lerp_fade).min(1.0);
        } else {
            self.state.badge_alpha = (self.state.badge_alpha - lerp_fade).max(0.0);
        }

        if self.state.popup_open {
            self.state.popup_alpha = (self.state.popup_alpha + lerp_popup).min(1.0);
        } else {
            self.state.popup_alpha = (self.state.popup_alpha - lerp_popup).max(0.0);
        }

        self.state.queue_scroll_y +=
            (self.state.queue_scroll_target_y - self.state.queue_scroll_y) * lerp_scroll;
        if (self.state.queue_scroll_target_y - self.state.queue_scroll_y).abs() < 0.5 {
            self.state.queue_scroll_y = self.state.queue_scroll_target_y;
        }

        self.sync_anim_timer();
        self.request_repaint();
    }

    fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let px = (lparam.0 & 0xFFFF) as i16 as f32;
        let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        let scale = self.dpi_scale();
        (px / scale, py / scale)
    }

    fn dpi_scale(&self) -> f32 {
        unsafe {
            let dpi = GetDpiForWindow(self.hwnd);
            if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 }
        }
    }

    fn hit_test(&self, x: f32, y: f32) -> HitTarget {
        if self.state.single_zip_modal.visible {
            let (_, _, cancel_rect, submit_rect) =
                single_zip_modal_rects(self.state.single_zip_modal.show_validation_error);
            if pt_in_rect(&cancel_rect, x, y) {
                return HitTarget::ModalCancel;
            }
            if pt_in_rect(&submit_rect, x, y) {
                return HitTarget::ModalSubmit;
            }
            return HitTarget::None;
        }

        if self.state.portable_modal.visible {
            let (_, cancel_rect, confirm_rect) = portable_modal_rects();
            if pt_in_rect(&cancel_rect, x, y) {
                return HitTarget::PortableCancel;
            }
            if pt_in_rect(&confirm_rect, x, y) {
                return HitTarget::PortableConfirm;
            }
            return HitTarget::None;
        }

        if self.state.password_modal.visible {
            let (_, _, cancel_rect, submit_rect) = password_modal_rects();
            if pt_in_rect(&self.state.password_modal.save_full_rect, x, y) {
                return HitTarget::PasswordSavePass;
            }
            if pt_in_rect(&cancel_rect, x, y) {
                return HitTarget::PasswordCancel;
            }
            if pt_in_rect(&submit_rect, x, y) {
                return HitTarget::PasswordSubmit;
            }
            return HitTarget::None;
        }

        if self.state.popup_open || self.state.popup_alpha > 0.05 {
            let pl = self.state.compute_popup_layout();
            if pt_in_rect(&pl.popup_rect, x, y) {
                if pt_in_rect(&pl.follow_rect, x, y) {
                    return HitTarget::BtnFollow;
                }
                if pl.max_scroll > 0.0 && pt_in_rect(&pl.scroll_track_rect, x, y) {
                    return HitTarget::QueueScrollbar;
                }
                return HitTarget::PopupQueue;
            }
        }

        if pt_in_rect(&BTN_FOLDER_ZIP_RECT, x, y) {
            return HitTarget::BtnFolderZip;
        }
        if pt_in_rect(&DROP_ZIP_RECT, x, y) {
            return HitTarget::DropZip;
        }
        if pt_in_rect(&BTN_FOLDER_UNZIP_RECT, x, y) {
            return HitTarget::BtnFolderUnzip;
        }
        if pt_in_rect(&DROP_UNZIP_RECT, x, y) {
            return HitTarget::DropUnzip;
        }

        for chk in &self.state.checkboxes {
            if pt_in_rect(&chk.rect, x, y) {
                return chk.hit;
            }
        }

        if pt_in_rect(&GLOBAL_PROGRESS_RECT, x, y) {
            return HitTarget::GlobalProgress;
        }
        let update_visible = self.state.update_button_visible();
        if self.state.is_operation_running {
            let (pause_rect, cancel_rect) = operation_control_rects(update_visible);
            if pt_in_rect(&pause_rect, x, y) {
                return HitTarget::BtnPause;
            }
            if pt_in_rect(&cancel_rect, x, y) {
                return HitTarget::BtnCancel;
            }
        }
        if update_visible && pt_in_rect(&BTN_UPDATE_RECT, x, y) {
            return HitTarget::BtnUpdate;
        }
        if pt_in_rect(&BTN_SETTINGS_RECT, x, y) {
            return HitTarget::BtnSettings;
        }
        if pt_in_rect(&BTN_UNIT_MODE_RECT, x, y) {
            return HitTarget::BtnUnitMode;
        }
        if pt_in_rect(&BTN_ADMIN_RECT, x, y) {
            return HitTarget::BtnAdmin;
        }
        if pt_in_rect(&BTN_ALWAYS_ON_TOP_RECT, x, y) {
            return HitTarget::BtnAlwaysOnTop;
        }
        if pt_in_rect(&BTN_EXIT_RECT, x, y) {
            return HitTarget::BtnExit;
        }

        HitTarget::None
    }

    fn is_pointer_target(&self, target: HitTarget) -> bool {
        match target {
            HitTarget::None | HitTarget::PopupQueue => false,
            HitTarget::BtnPause | HitTarget::BtnCancel => {
                self.state.is_operation_running && !self.state.is_cancelling
            }
            HitTarget::BtnAdmin => !self.state.is_admin,
            HitTarget::BtnUpdate => self
                .state
                .update_state
                .as_ref()
                .is_some_and(|u| u.status != UpdateStatus::Downloading),
            _ => true,
        }
    }

    fn show_queue_popup(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_POPUP_CLOSE);
        }
        self.state.popup_close_at = None;
        if !self.state.popup_open {
            self.state.popup_open = true;
            self.sync_anim_timer();
            self.request_repaint();
        }
    }

    fn schedule_close_queue_popup(&mut self, immediate: bool) {
        if self.state.popup_pinned && !immediate {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_POPUP_CLOSE);
        }
        if immediate {
            self.state.popup_close_at = None;
            if self.state.popup_open {
                self.state.popup_open = false;
                self.sync_anim_timer();
                self.request_repaint();
            }
        } else {
            self.state.popup_close_at = Some(Instant::now() + Duration::from_millis(600));
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_POPUP_CLOSE, 600, None);
            }
        }
    }

    fn update_hover(&mut self, x: f32, y: f32) {
        let prev = self.state.hover_target;
        let next = self.hit_test(x, y);

        if next == HitTarget::GlobalProgress
            || next == HitTarget::PopupQueue
            || next == HitTarget::BtnFollow
            || next == HitTarget::QueueScrollbar
        {
            self.show_queue_popup();
        } else if matches!(
            prev,
            HitTarget::GlobalProgress
                | HitTarget::PopupQueue
                | HitTarget::BtnFollow
                | HitTarget::QueueScrollbar
        ) {
            self.schedule_close_queue_popup(false);
        }

        if prev != next {
            self.state.hover_target = next;
            self.request_repaint();
        }
    }

    fn trigger_zip(&mut self, paths: Vec<String>) -> Option<PendingUiAction> {
        if self.state.is_operation_running || self.state.password_modal.visible || paths.is_empty() {
            return None;
        }
        if self.state.settings.single_folder_zip {
            let default_name = get_default_zip_name(&paths);
            self.state.single_zip_modal.pending_paths = paths;
            self.state.single_zip_modal.show_validation_error = false;
            self.state.single_zip_modal.visible = true;
            self.request_repaint();
            Some(PendingUiAction::OpenEdit(default_name))
        } else {
            self.execute_zip(paths, None);
            None
        }
    }

    fn execute_zip(&mut self, paths: Vec<String>, single_name: Option<String>) {
        self.state.is_operation_running = true;
        self.state.is_paused = false;
        self.state.is_cancelling = false;
        self.state.current_is_zip = true;
        self.state.queue_items = if let Some(ref name) = single_name {
            vec![QueueItemState {
                id: "single".to_string(),
                name: format!("{name}.zip"),
                total_bytes: 0,
                total_files: 0,
                bytes_processed: 0,
                files_processed: 0,
                completed: false,
                success: None,
                cancelled: false,
                is_zip: true,
                anim_byte_ratio: 0.0,
                anim_file_ratio: 0.0,
            }]
        } else {
            paths
                .iter()
                .enumerate()
                .map(|(idx, p)| {
                    let name = std::path::Path::new(p)
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    QueueItemState {
                        id: format!("item_{idx}"),
                        name,
                        total_bytes: 0,
                        total_files: 0,
                        bytes_processed: 0,
                        files_processed: 0,
                        completed: false,
                        success: None,
                        cancelled: false,
                        is_zip: true,
                        anim_byte_ratio: 0.0,
                        anim_file_ratio: 0.0,
                    }
                })
                .collect()
        };
        self.rebuild_queue_index();
        self.reset_progress(true);
        self.taskbar.set_state(TaskbarState::Indeterminate);

        let token = Arc::new(CancellationToken::new());
        self.cancel_token = Some(token.clone());
        start_zip_batch(
            self.sink.clone(),
            token,
            paths,
            self.state.custom_zip_dest.clone(),
            self.state.settings.delete_zip,
            self.state.settings.fast_zip,
            self.state.settings.predict_ext,
            self.state.settings.keep_mtime_zip,
            single_name,
        );
        self.sync_anim_timer();
        self.request_repaint();
    }

    fn trigger_unzip(&mut self, paths: Vec<String>) {
        if self.state.is_operation_running || self.state.password_modal.visible || paths.is_empty() {
            return;
        }
        self.execute_unzip(paths, None, false);
    }

    fn execute_unzip(
        &mut self,
        paths: Vec<String>,
        password: Option<String>,
        save_password_on_success: bool,
    ) {
        if paths.is_empty() {
            return;
        }
        let paths: Vec<String> = archive_helper_core::deduplicate_archive_paths(
            &paths.iter().map(std::path::PathBuf::from).collect::<Vec<_>>(),
        )
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
        self.state.is_operation_running = true;
        self.state.is_paused = false;
        self.state.is_cancelling = false;
        self.state.current_is_zip = false;
        self.state.queue_items = paths
            .iter()
            .enumerate()
            .map(|(idx, p)| {
                let name = std::path::Path::new(p)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                QueueItemState {
                    id: format!("item_{idx}"),
                    name,
                    total_bytes: 0,
                    total_files: 0,
                    bytes_processed: 0,
                    files_processed: 0,
                    completed: false,
                    success: None,
                    cancelled: false,
                    is_zip: false,
                    anim_byte_ratio: 0.0,
                    anim_file_ratio: 0.0,
                }
            })
            .collect();
        self.rebuild_queue_index();
        self.reset_progress(false);
        self.taskbar.set_state(TaskbarState::Indeterminate);

        let token = Arc::new(CancellationToken::new());
        self.cancel_token = Some(token.clone());
        start_unzip_batch(
            self.sink.clone(),
            token,
            paths,
            self.state.custom_unzip_dest.clone(),
            self.state.settings.delete_unzip,
            self.state.settings.fast_unzip,
            self.state.settings.keep_top_dir,
            self.state.settings.keep_mtime_unzip,
            password,
            save_password_on_success,
        );
        self.sync_anim_timer();
        self.request_repaint();
    }

    fn rebuild_queue_index(&mut self) {
        self.state.queue_index_by_id.clear();
        for (i, item) in self.state.queue_items.iter().enumerate() {
            self.state.queue_index_by_id.insert(item.id.clone(), i);
        }
    }

    fn reset_progress(&mut self, is_zip: bool) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_BADGE_HIDE);
        }
        self.state.current_is_zip = is_zip;
        self.state.processed_bytes_all = 0;
        self.state.processed_files_all = 0;
        self.state.completed_items_count = 0;
        self.state.last_progress_total_bytes = 0;
        self.state.last_progress_total_files = 0;
        self.state.anim_byte_ratio = 0.0;
        self.state.anim_file_ratio = 0.0;
        self.state.target_byte_ratio = 0.0;
        self.state.target_file_ratio = 0.0;
        self.state.badge_visible = false;
        self.state.badge_alpha = 0.0;
        self.state.badge_hide_at = None;
        self.state.show_summary = true;
        self.state.counter_text = format!("0/{}", self.state.queue_items.len().max(1));
        self.state.summary_bytes_text.clear();
        self.state.summary_files_text.clear();
        self.state.queue_scroll_y = 0.0;
        self.state.queue_scroll_target_y = 0.0;
    }

    fn update_global_progress_targets(&mut self) {
        let is_binary = self.state.settings.use_binary_units;
        let eff_bytes = if self.state.grand_total_bytes > 0 {
            self.state.grand_total_bytes
        } else if self.state.last_progress_total_bytes > 0 {
            self.state.last_progress_total_bytes
        } else {
            1
        };
        let eff_files = if self.state.grand_total_files > 0 {
            self.state.grand_total_files
        } else if self.state.last_progress_total_files > 0 {
            self.state.last_progress_total_files as usize
        } else {
            1
        };

        self.state.target_byte_ratio =
            (self.state.processed_bytes_all as f32 / eff_bytes as f32).clamp(0.0, 1.0);
        self.state.target_file_ratio =
            (self.state.processed_files_all as f32 / eff_files as f32).clamp(0.0, 1.0);

        self.state.counter_text = format!(
            "{}/{}",
            self.state.completed_items_count,
            self.state.queue_items.len()
        );
        self.state.summary_bytes_text = if self.state.grand_total_bytes > 0 {
            format!(
                "{} / {}",
                format_bytes(self.state.processed_bytes_all, is_binary),
                format_bytes(self.state.grand_total_bytes, is_binary)
            )
        } else {
            String::new()
        };
        self.state.summary_files_text = if self.state.grand_total_files > 0 {
            format!("({}/{})", self.state.processed_files_all, self.state.grand_total_files)
        } else {
            String::new()
        };
        self.state.show_summary = true;
        if self.state.is_operation_running {
            self.taskbar.set_state(self.compute_active_taskbar_state());
        }
        self.trigger_auto_scroll(false);
    }

    fn compute_active_taskbar_state(&self) -> TaskbarState {
        if self.state.is_paused {
            let val = match self.compute_running_taskbar_state() {
                TaskbarState::Normal(v) if v > 0 => v,
                _ => PROGRESS_TOTAL,
            };
            TaskbarState::Paused(val)
        } else {
            self.compute_running_taskbar_state()
        }
    }

    fn compute_running_taskbar_state(&self) -> TaskbarState {
        let has_bytes =
            self.state.grand_total_bytes > 0 || self.state.last_progress_total_bytes > 0;
        let has_files =
            self.state.grand_total_files > 0 || self.state.last_progress_total_files > 0;
        if has_bytes {
            TaskbarState::from_ratio(self.state.target_byte_ratio)
        } else if has_files {
            TaskbarState::from_ratio(self.state.target_file_ratio)
        } else {
            TaskbarState::Indeterminate
        }
    }

    fn trigger_auto_scroll(&mut self, force_teleport: bool) {
        if !self.state.follow_enabled || self.state.queue_items.is_empty() {
            return;
        }
        let mut active = Vec::new();
        for (i, item) in self.state.queue_items.iter().enumerate() {
            if !item.completed && (item.bytes_processed > 0 || active.is_empty()) {
                active.push(i);
            }
        }
        if active.is_empty() {
            return;
        }
        let middle_idx = active[active.len() / 2];
        let row = (middle_idx / 2) as f32;
        let item_top = row * 30.0;
        let pl = self.state.compute_popup_layout();
        let viewport_h = pl.list_rect.bottom - pl.list_rect.top;
        let target = (item_top - viewport_h * 0.5 + 12.0).clamp(0.0, pl.max_scroll);

        if (self.state.queue_scroll_y - target).abs() < 4.0 && !force_teleport {
            return;
        }
        let now = Instant::now();
        let too_fast = self
            .state
            .last_auto_scroll_at
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(140))
            || (self.state.queue_scroll_y - target).abs() > 120.0;
        self.state.last_auto_scroll_at = Some(now);
        self.state.queue_scroll_target_y = target;
        if force_teleport || too_fast {
            self.state.queue_scroll_y = target;
        }
    }

    fn drain_events(&mut self) -> Vec<PendingUiAction> {
        let mut dirty = false;
        let mut actions = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            dirty = true;
            match ev {
                AppEvent::OpInit(p) => {
                    self.state.is_operation_running = true;
                    self.state.grand_total_bytes = p.grand_total_bytes;
                    self.state.grand_total_files = p.grand_total_files;
                    self.state.queue_items = p
                        .items
                        .into_iter()
                        .map(|it| QueueItemState {
                            id: it.id,
                            name: it.name,
                            total_bytes: it.total_bytes,
                            total_files: it.total_files,
                            bytes_processed: 0,
                            files_processed: 0,
                            completed: false,
                            success: None,
                            cancelled: false,
                            is_zip: p.is_zip,
                            anim_byte_ratio: 0.0,
                            anim_file_ratio: 0.0,
                        })
                        .collect();
                    self.rebuild_queue_index();
                    self.reset_progress(p.is_zip);
                    self.taskbar.set_state(self.compute_active_taskbar_state());
                    self.trigger_auto_scroll(true);
                    let is_binary = self.state.settings.use_binary_units;
                    self.state.counter_text = format!("0/{}", p.total_items);
                    self.state.summary_bytes_text = if p.grand_total_bytes > 0 {
                        format!("0 B / {}", format_bytes(p.grand_total_bytes, is_binary))
                    } else {
                        String::new()
                    };
                    self.state.summary_files_text = if p.grand_total_files > 0 {
                        format!("(0/{})", p.grand_total_files)
                    } else {
                        String::new()
                    };
                    self.state.show_summary = true;
                }
                AppEvent::ItemCompleted(p) => {
                    if let Some(&idx) = self.state.queue_index_by_id.get(&p.id) {
                        let item = &mut self.state.queue_items[idx];
                        if !item.completed {
                            item.completed = true;
                            self.state.completed_items_count += 1;
                        }
                        item.success = Some(p.success);
                        item.cancelled = p.cancelled;
                        if p.success {
                            if item.total_bytes == 0 {
                                item.total_bytes = p.bytes;
                            }
                            if item.total_files == 0 {
                                item.total_files = p.files;
                            }
                            self.state.processed_bytes_all +=
                                item.total_bytes.saturating_sub(item.bytes_processed);
                            self.state.processed_files_all +=
                                item.total_files.saturating_sub(item.files_processed);
                            item.bytes_processed = item.total_bytes;
                            item.files_processed = item.total_files;
                            item.anim_byte_ratio = 1.0;
                            item.anim_file_ratio = 1.0;
                        }
                        self.update_global_progress_targets();
                    }
                }
                AppEvent::OpProgress(p) => {
                    let idx_opt = self
                        .state
                        .queue_index_by_id
                        .get(&p.id)
                        .copied()
                        .or_else(|| {
                            p.current_item_name.as_deref().and_then(|name| {
                                self.state.queue_items.iter().position(|q| q.name == name)
                            })
                        })
                        .or_else(|| {
                            (p.item_index < self.state.queue_items.len()).then_some(p.item_index)
                        })
                        .or_else(|| (self.state.queue_items.len() == 1).then_some(0));

                    if p.total_bytes > 0 {
                        self.state.last_progress_total_bytes = p.total_bytes as u64;
                    }
                    if p.total_files > 0 {
                        self.state.last_progress_total_files = p.total_files as u64;
                    }

                    if let Some(idx) = idx_opt {
                        let item = &mut self.state.queue_items[idx];
                        if item.completed {
                            continue;
                        }
                        if item.total_bytes == 0 && p.total_bytes > 0 {
                            item.total_bytes = p.total_bytes;
                        }
                        if item.total_files == 0 && p.total_files > 0 {
                            item.total_files = p.total_files;
                        }
                        if p.bytes_processed >= item.bytes_processed {
                            self.state.processed_bytes_all +=
                                p.bytes_processed - item.bytes_processed;
                        } else {
                            self.state.processed_bytes_all = self
                                .state
                                .processed_bytes_all
                                .saturating_sub(item.bytes_processed - p.bytes_processed);
                        }
                        if p.files_processed >= item.files_processed {
                            self.state.processed_files_all +=
                                p.files_processed - item.files_processed;
                        } else {
                            self.state.processed_files_all = self
                                .state
                                .processed_files_all
                                .saturating_sub(item.files_processed - p.files_processed);
                        }
                        item.bytes_processed = p.bytes_processed;
                        item.files_processed = p.files_processed;
                    }
                    self.update_global_progress_targets();
                }
                AppEvent::PasswordNeeded(p) => {
                    self.state.is_operation_running = false;
                    self.state.is_paused = false;
                    self.state.is_cancelling = false;
                    self.cancel_token = None;
                    let subtitle = match p.paths.as_slice() {
                        [] => "Archive".to_string(),
                        [single] => std::path::Path::new(single)
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_string(),
                        [first, rest @ ..] => {
                            let name = std::path::Path::new(first)
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy();
                            format!("{name} (+{} more)", rest.len())
                        }
                    };
                    self.state.password_modal.visible = true;
                    self.state.password_modal.pending_paths = p.paths;
                    self.state.password_modal.subtitle = subtitle;
                    self.state.password_modal.wrong_password = p.wrong_password;
                    let paused_val = match self.compute_running_taskbar_state() {
                        TaskbarState::Normal(v) if v > 0 => v,
                        _ => PROGRESS_TOTAL,
                    };
                    self.taskbar.set_state(TaskbarState::Paused(paused_val));
                    actions.push(PendingUiAction::OpenPwEdit);
                }
                AppEvent::OpCompleted(res) => {
                    self.state.is_operation_running = false;
                    self.state.is_paused = false;
                    self.state.is_cancelling = false;
                    self.cancel_token = None;
                    let is_binary = self.state.settings.use_binary_units;
                    if res.success {
                        self.state.target_byte_ratio = 1.0;
                        self.state.target_file_ratio = 1.0;
                        self.state.anim_byte_ratio = 1.0;
                        self.state.anim_file_ratio = 1.0;
                        self.state.badge_visible = true;
                        self.state.badge_hide_at = Some(Instant::now() + Duration::from_millis(3500));
                        self.taskbar.set_state(TaskbarState::Normal(PROGRESS_TOTAL));
                        unsafe {
                            SetTimer(Some(self.hwnd), TIMER_BADGE_HIDE, 3500, None);
                        }
                        self.state.counter_text =
                            format!("{}/{}", res.items_completed, res.total_items);
                        self.state.summary_bytes_text = format_bytes(res.total_bytes, is_binary);
                        self.state.summary_files_text = format!("({})", res.total_files);
                        self.state.show_summary = true;

                        for q in &mut self.state.queue_items {
                            if !q.completed {
                                q.completed = true;
                                self.state.completed_items_count += 1;
                                if q.success.is_none() {
                                    q.success = Some(true);
                                }
                                if q.total_bytes > 0 {
                                    self.state.processed_bytes_all +=
                                        q.total_bytes.saturating_sub(q.bytes_processed);
                                    q.bytes_processed = q.total_bytes;
                                }
                                if q.total_files > 0 {
                                    self.state.processed_files_all +=
                                        q.total_files.saturating_sub(q.files_processed);
                                    q.files_processed = q.total_files;
                                }
                            }
                        }
                    } else if res.cancelled {
                        for q in &mut self.state.queue_items {
                            if !q.completed {
                                q.completed = true;
                                q.success = Some(false);
                                q.cancelled = true;
                                self.state.completed_items_count += 1;
                            }
                        }
                        self.state.badge_visible = false;
                        self.state.badge_alpha = 0.0;
                        self.state.badge_hide_at = None;
                        self.state.counter_text = if res.items_completed > 0 {
                            format!("Cancelled ({}/{})", res.items_completed, res.total_items)
                        } else {
                            "Cancelled".to_string()
                        };
                        self.state.summary_bytes_text.clear();
                        self.state.summary_files_text.clear();
                        self.state.show_summary = false;
                        self.taskbar.clear();
                    } else {
                        for q in &mut self.state.queue_items {
                            if !q.completed {
                                q.completed = true;
                                q.success = Some(false);
                                self.state.completed_items_count += 1;
                            }
                        }
                        self.state.counter_text = "Error".to_string();
                        let err_val = match self.compute_running_taskbar_state() {
                            TaskbarState::Normal(p) if p > 0 => p,
                            _ => PROGRESS_TOTAL,
                        };
                        self.taskbar.set_state(TaskbarState::Error(err_val));
                        if let Some(err) = res.error_message {
                            eprintln!("Operation failed: {err}");
                        }
                    }
                }
                AppEvent::UpdateState(upd) => {
                    self.state.update_state = Some(upd);
                }
                AppEvent::FolderPicked { is_zip, path } => {
                    if let Some(p) = path {
                        if is_zip {
                            self.state.custom_zip_dest = Some(p);
                        } else {
                            self.state.custom_unzip_dest = Some(p);
                        }
                    }
                }
                AppEvent::DragEnter { paths: _, x, y } | AppEvent::DragOver { x, y } => {
                    let next = if pt_in_rect(&BTN_FOLDER_ZIP_RECT, x, y) {
                        DragHighlight::BtnFolderZip
                    } else if pt_in_rect(&DROP_ZIP_RECT, x, y) {
                        DragHighlight::DropZip
                    } else if pt_in_rect(&BTN_FOLDER_UNZIP_RECT, x, y) {
                        DragHighlight::BtnFolderUnzip
                    } else if pt_in_rect(&DROP_UNZIP_RECT, x, y) {
                        DragHighlight::DropUnzip
                    } else {
                        DragHighlight::None
                    };
                    if self.state.drag_highlight != next {
                        self.state.drag_highlight = next;
                    }
                }
                AppEvent::DragLeave => {
                    self.state.drag_highlight = DragHighlight::None;
                }
                AppEvent::DragDrop { paths, x, y } => {
                    self.state.drag_highlight = DragHighlight::None;
                    if !paths.is_empty() {
                        if pt_in_rect(&BTN_FOLDER_ZIP_RECT, x, y) {
                            self.state.custom_zip_dest = Some(paths[0].clone());
                        } else if pt_in_rect(&BTN_FOLDER_UNZIP_RECT, x, y) {
                            self.state.custom_unzip_dest = Some(paths[0].clone());
                        } else if pt_in_rect(&DROP_ZIP_RECT, x, y) {
                            if let Some(action) = self.trigger_zip(paths) {
                                actions.push(action);
                            }
                        } else if pt_in_rect(&DROP_UNZIP_RECT, x, y) {
                            self.trigger_unzip(paths);
                        }
                    }
                }
            }
        }
        if dirty {
            self.sync_anim_timer();
            self.request_repaint();
        }
        actions
    }

    fn read_edit_hwnd(edit_opt: Option<HWND>) -> String {
        let Some(edit_hwnd) = edit_opt else {
            return String::new();
        };
        unsafe {
            let len = GetWindowTextLengthW(edit_hwnd);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let copied = GetWindowTextW(edit_hwnd, &mut buf);
            String::from_utf16_lossy(&buf[..copied as usize])
        }
    }

    fn read_edit_text(&self) -> String {
        Self::read_edit_hwnd(self.edit_hwnd)
    }

    fn read_pw_text(&self) -> String {
        Self::read_edit_hwnd(self.pw_edit_hwnd)
    }

    fn handle_pw_submit(&mut self) -> Option<PendingUiAction> {
        let pw = self.read_pw_text();
        if pw.is_empty() {
            self.state.password_modal.wrong_password = true;
            self.request_repaint();
            return Some(PendingUiAction::FocusPwEdit);
        }
        self.state.password_modal.visible = false;
        let save = self.state.password_modal.save_checked;
        let paths = std::mem::take(&mut self.state.password_modal.pending_paths);
        self.execute_unzip(paths, Some(pw), save);
        Some(PendingUiAction::ClosePwEdit)
    }

    fn handle_pw_cancel(&mut self) -> Option<PendingUiAction> {
        self.state.password_modal.visible = false;
        self.state.password_modal.wrong_password = false;
        self.state.password_modal.save_checked = false;
        self.state.password_modal.pending_paths.clear();
        self.state.is_paused = false;
        self.state.is_cancelling = false;
        self.cancel_token = None;
        self.state.counter_text.clear();
        self.state.summary_bytes_text.clear();
        self.state.summary_files_text.clear();
        self.state.show_summary = false;
        self.taskbar.clear();
        self.sync_anim_timer();
        self.request_repaint();
        Some(PendingUiAction::ClosePwEdit)
    }

    fn handle_modal_submit(&mut self) -> Option<PendingUiAction> {
        let name = self.read_edit_text().trim().to_string();
        if !validate_archive_name(&name) {
            self.state.single_zip_modal.show_validation_error = true;
            let text_now = self.read_edit_text();
            self.request_repaint();
            return Some(PendingUiAction::OpenEdit(text_now));
        }
        self.state.single_zip_modal.visible = false;
        self.state.single_zip_modal.show_validation_error = false;
        let paths = std::mem::take(&mut self.state.single_zip_modal.pending_paths);
        self.execute_zip(paths, Some(name));
        Some(PendingUiAction::CloseEdit)
    }

    fn handle_modal_cancel(&mut self) -> Option<PendingUiAction> {
        self.state.single_zip_modal.visible = false;
        self.state.single_zip_modal.show_validation_error = false;
        self.state.single_zip_modal.pending_paths.clear();
        self.request_repaint();
        Some(PendingUiAction::CloseEdit)
    }

    fn handle_click(&mut self, target: HitTarget, x: f32, y: f32) -> Option<PendingUiAction> {
        if self.state.popup_pinned
            && !matches!(
                target,
                HitTarget::PopupQueue
                    | HitTarget::BtnFollow
                    | HitTarget::QueueScrollbar
                    | HitTarget::GlobalProgress
                    | HitTarget::BtnPause
                    | HitTarget::BtnCancel
            )
        {
            self.state.popup_pinned = false;
            self.schedule_close_queue_popup(true);
        }

        match target {
            HitTarget::BtnFolderZip => {
                let sink = self.sink.clone();
                std::thread::spawn(move || {
                    let path = rfd::FileDialog::new()
                        .set_title("Choose Destination Folder")
                        .pick_folder()
                        .map(|p| p.to_string_lossy().to_string());
                    sink(AppEvent::FolderPicked { is_zip: true, path });
                });
            }
            HitTarget::BtnFolderUnzip => {
                let sink = self.sink.clone();
                std::thread::spawn(move || {
                    let path = rfd::FileDialog::new()
                        .set_title("Choose Destination Folder")
                        .pick_folder()
                        .map(|p| p.to_string_lossy().to_string());
                    sink(AppEvent::FolderPicked {
                        is_zip: false,
                        path,
                    });
                });
            }
            HitTarget::ChkDeleteZip
            | HitTarget::ChkFastZip
            | HitTarget::ChkPredictExt
            | HitTarget::ChkKeepMtimeZip
            | HitTarget::ChkSingleFolderZip
            | HitTarget::ChkDeleteUnzip
            | HitTarget::ChkFastUnzip
            | HitTarget::ChkKeepTopDir
            | HitTarget::ChkKeepMtimeUnzip => {
                if let Some(chk) = self.state.checkboxes.iter().find(|c| c.hit == target) {
                    let id = chk.id;
                    self.state.toggle_checkbox(id);
                }
            }
            HitTarget::GlobalProgress => {
                self.state.popup_pinned = !self.state.popup_pinned;
                if self.state.popup_pinned {
                    self.show_queue_popup();
                } else {
                    self.schedule_close_queue_popup(true);
                }
            }
            HitTarget::BtnPause => {
                if self.state.is_operation_running && !self.state.is_cancelling {
                    if let Some(token) = &self.cancel_token {
                        self.state.is_paused = token.toggle_pause();
                        self.taskbar.set_state(self.compute_active_taskbar_state());
                    }
                }
            }
            HitTarget::BtnCancel => {
                if self.state.is_operation_running && !self.state.is_cancelling {
                    if let Some(token) = &self.cancel_token {
                        token.cancel();
                    }
                    self.state.is_paused = false;
                    self.state.is_cancelling = true;
                    self.taskbar.set_state(self.compute_active_taskbar_state());
                }
            }
            HitTarget::BtnFollow => {
                self.state.follow_enabled = !self.state.follow_enabled;
                if self.state.follow_enabled {
                    self.trigger_auto_scroll(true);
                }
            }
            HitTarget::QueueScrollbar => {
                let pl = self.state.compute_popup_layout();
                if pl.max_scroll > 0.0 {
                    let thumb_h = pl.scroll_thumb_rect.bottom - pl.scroll_thumb_rect.top;
                    let track_h = (pl.list_rect.bottom - pl.list_rect.top - thumb_h).max(1.0);
                    let target_top = (y - thumb_h * 0.5 - pl.list_rect.top).clamp(0.0, track_h);
                    let scroll = (target_top / track_h) * pl.max_scroll;
                    self.state.queue_scroll_y = scroll;
                    self.state.queue_scroll_target_y = scroll;
                    let _ = x;
                }
            }
            HitTarget::BtnSettings => return Some(PendingUiAction::OpenSettings),
            HitTarget::BtnUnitMode => {
                self.state.settings.use_binary_units = !self.state.settings.use_binary_units;
                self.state.settings.save();
                if self.state.show_summary && !self.state.summary_bytes_text.is_empty() {
                    if self.state.is_operation_running {
                        self.update_global_progress_targets();
                    } else if let Some(last) = self.state.queue_items.iter().map(|q| q.total_bytes).reduce(|a, b| a + b) {
                        self.state.summary_bytes_text =
                            format_bytes(last, self.state.settings.use_binary_units);
                    }
                }
            }
            HitTarget::BtnAdmin => {
                if !self.state.is_admin {
                    restart_as_admin();
                }
            }
            HitTarget::BtnAlwaysOnTop => {
                let next = !self.state.settings.always_on_top;
                self.state.settings.always_on_top = next;
                self.state.settings.save();
                self.sync_anim_timer();
                self.request_repaint();
                return Some(PendingUiAction::SetAlwaysOnTop(next));
            }
            HitTarget::BtnExit => {
                if let Some(token) = &self.cancel_token {
                    token.cancel();
                }
                return Some(PendingUiAction::DestroyWindow);
            }
            HitTarget::BtnUpdate => {
                if let Some(upd) = self.state.update_state.clone() {
                    match upd.status {
                        UpdateStatus::Available => {
                            if let Some(u) = &self.updater {
                                u.trigger_download();
                            }
                        }
                        UpdateStatus::Downloaded if !self.state.is_operation_running => {
                            if upd.mode == InstallMode::Portable {
                                let ver = upd
                                    .available_version
                                    .map(|v| format!(" v{v}"))
                                    .unwrap_or_default();
                                self.state.portable_modal.title = format!("Update portable{ver}?");
                                self.state.portable_modal.visible = true;
                            } else if let Some(u) = &self.updater {
                                let hwnd_raw = self.hwnd.0 as isize;
                                u.trigger_install(move || unsafe {
                                    let hwnd = HWND(hwnd_raw as *mut _);
                                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            HitTarget::ModalCancel => {
                let action = self.handle_modal_cancel();
                self.sync_anim_timer();
                self.request_repaint();
                return action;
            }
            HitTarget::ModalSubmit => {
                let action = self.handle_modal_submit();
                self.sync_anim_timer();
                self.request_repaint();
                return action;
            }
            HitTarget::PortableCancel => {
                self.state.portable_modal.visible = false;
            }
            HitTarget::PortableConfirm => {
                self.state.portable_modal.visible = false;
                if let Some(u) = &self.updater {
                    let hwnd_raw = self.hwnd.0 as isize;
                    u.trigger_install(move || unsafe {
                        let hwnd = HWND(hwnd_raw as *mut _);
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    });
                }
            }
            HitTarget::PasswordSavePass => {
                self.state.password_modal.save_checked = !self.state.password_modal.save_checked;
                self.request_repaint();
                return Some(PendingUiAction::FocusPwEdit);
            }
            HitTarget::PasswordCancel => return self.handle_pw_cancel(),
            HitTarget::PasswordSubmit => return self.handle_pw_submit(),
            _ => {}
        }
        self.sync_anim_timer();
        self.request_repaint();
        None
    }
}

unsafe fn open_edit_control(hwnd: HWND, cell: &RefCell<AppController>, initial_text: &str) {
    let (existing_edit, font_family, scale, x, y, w, h) = {
        let ctrl = cell.borrow();
        let (_, input_rect, _, _) =
            single_zip_modal_rects(ctrl.state.single_zip_modal.show_validation_error);
        let scale = ctrl.dpi_scale();
        let x = ((input_rect.left + 10.0) * scale).round() as i32;
        let y = ((input_rect.top + chrome::TITLEBAR_HEIGHT + 7.0) * scale).round() as i32;
        let w = ((input_rect.right - input_rect.left - 20.0) * scale).round() as i32;
        let h = ((input_rect.bottom - input_rect.top - 14.0) * scale).round() as i32;
        (
            ctrl.edit_hwnd,
            ctrl.renderer.ui_font_family_name(),
            scale,
            x,
            y,
            w,
            h,
        )
    };

    let edit_hwnd = if let Some(h) = existing_edit {
        h
    } else {
        let hinstance = GetModuleHandleW(None).unwrap();
        let edit_font = CreateFontW(
            -(13.0 * scale).round() as i32,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            &font_family,
        );
        let created = CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            PCWSTR::null(),
            WS_CHILD
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0,
            0,
            100,
            20,
            Some(hwnd),
            None,
            Some(hinstance.into()),
            None,
        )
        .expect("Failed to create modal input");
        SendMessageW(
            created,
            WM_SETFONT,
            Some(WPARAM(edit_font.0 as usize)),
            Some(LPARAM(1)),
        );
        let _ = SetWindowSubclass(created, Some(edit_subclass_proc), 1, hwnd.0 as usize);
        let mut ctrl = cell.borrow_mut();
        ctrl.edit_font = Some(edit_font);
        ctrl.edit_hwnd = Some(created);
        created
    };

    let wide = HSTRING::from(initial_text);
    let _ = SetWindowTextW(edit_hwnd, &wide);
    let _ = SetWindowPos(edit_hwnd, None, x, y, w, h, SWP_NOZORDER);
    let _ = ShowWindow(edit_hwnd, SW_SHOW);
    let _ = SetFocus(Some(edit_hwnd));
    SendMessageW(edit_hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
}

unsafe fn close_edit_control(hwnd: HWND, cell: &RefCell<AppController>) {
    let edit_hwnd = cell.borrow().edit_hwnd;
    if let Some(edit_hwnd) = edit_hwnd {
        let _ = ShowWindow(edit_hwnd, SW_HIDE);
        let _ = SetFocus(Some(hwnd));
    }
}

unsafe fn open_pw_edit_control(hwnd: HWND, cell: &RefCell<AppController>) {
    let (existing_edit, font_family, scale) = {
        let ctrl = cell.borrow();
        (
            ctrl.pw_edit_hwnd,
            ctrl.renderer.ui_font_family_name(),
            ctrl.dpi_scale(),
        )
    };
    let edit_hwnd = if let Some(h) = existing_edit {
        h
    } else {
        let hinstance = GetModuleHandleW(None).unwrap();
        let edit_font = CreateFontW(
            -(13.0 * scale).round() as i32,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            &font_family,
        );
        let created = CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            PCWSTR::null(),
            WS_CHILD | WS_TABSTOP | WINDOW_STYLE((ES_AUTOHSCROLL | ES_PASSWORD) as u32),
            0,
            0,
            100,
            20,
            Some(hwnd),
            None,
            Some(hinstance.into()),
            None,
        )
        .expect("Failed to create password input");
        SendMessageW(
            created,
            WM_SETFONT,
            Some(WPARAM(edit_font.0 as usize)),
            Some(LPARAM(1)),
        );
        let _ = SetWindowSubclass(created, Some(pw_edit_subclass_proc), 2, hwnd.0 as usize);
        let mut ctrl = cell.borrow_mut();
        ctrl.pw_edit_font = Some(edit_font);
        ctrl.pw_edit_hwnd = Some(created);
        created
    };
    let (_, input_rect, _, _) = password_modal_rects();
    let x = ((input_rect.left + 8.0) * scale).round() as i32;
    let y = ((input_rect.top + chrome::TITLEBAR_HEIGHT + 6.0) * scale).round() as i32;
    let w = ((input_rect.right - input_rect.left - 16.0) * scale).round() as i32;
    let h = ((input_rect.bottom - input_rect.top - 12.0) * scale).round() as i32;
    let _ = SetWindowTextW(edit_hwnd, w!(""));
    let _ = SetWindowPos(edit_hwnd, None, x, y, w, h, SWP_NOZORDER);
    let _ = ShowWindow(edit_hwnd, SW_SHOW);
    let _ = SetFocus(Some(edit_hwnd));
}

unsafe fn close_pw_edit_control(hwnd: HWND, cell: &RefCell<AppController>) {
    let edit_hwnd = cell.borrow().pw_edit_hwnd;
    if let Some(edit_hwnd) = edit_hwnd {
        let _ = ShowWindow(edit_hwnd, SW_HIDE);
        let _ = SetFocus(Some(hwnd));
    }
}

unsafe fn focus_pw_edit_control(cell: &RefCell<AppController>) {
    let edit_hwnd = cell.borrow().pw_edit_hwnd;
    if let Some(edit_hwnd) = edit_hwnd {
        let _ = SetFocus(Some(edit_hwnd));
    }
}

unsafe fn flush_taskbar(hwnd: HWND) {
    loop {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<AppController>;
        if ptr.is_null() {
            break;
        }
        let Some(sync) = (*ptr).borrow_mut().taskbar.begin_sync() else {
            break;
        };
        let done = sync.run();
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<AppController>;
        if ptr.is_null() {
            break;
        }
        if !(*ptr).borrow_mut().taskbar.finish_sync(done) {
            break;
        }
    }
}

unsafe fn run_pending_action(hwnd: HWND, cell: &RefCell<AppController>, action: PendingUiAction) {
    match action {
        PendingUiAction::OpenEdit(text) => open_edit_control(hwnd, cell, &text),
        PendingUiAction::CloseEdit => close_edit_control(hwnd, cell),
        PendingUiAction::OpenPwEdit => open_pw_edit_control(hwnd, cell),
        PendingUiAction::ClosePwEdit => close_pw_edit_control(hwnd, cell),
        PendingUiAction::FocusPwEdit => focus_pw_edit_control(cell),
        PendingUiAction::SetAlwaysOnTop(top) => {
            let z = if top { HWND_TOPMOST } else { HWND_NOTOPMOST };
            let _ = SetWindowPos(hwnd, Some(z), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        }
        PendingUiAction::OpenSettings => {
            default_apps_win::open_or_focus_default_apps(None, 0);
        }
        PendingUiAction::DestroyWindow => {
            default_apps_win::close_default_apps_if_open();
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn item_byte_target(q: &QueueItemState) -> f32 {
    if q.total_bytes > 0 {
        (q.bytes_processed as f32 / q.total_bytes as f32).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn item_file_target(q: &QueueItemState) -> f32 {
    if q.total_files > 0 {
        (q.files_processed as f32 / q.total_files as f32).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn restart_as_admin() {
    use std::os::windows::ffi::OsStrExt;
    if let Ok(current_exe) = std::env::current_exe() {
        let exe_wide: Vec<u16> = current_exe
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        let op_wide: Vec<u16> = std::ffi::OsStr::new("runas")
            .encode_wide()
            .chain(Some(0))
            .collect();
        unsafe {
            let res = ShellExecuteW(
                None,
                PCWSTR(op_wide.as_ptr()),
                PCWSTR(exe_wide.as_ptr()),
                None,
                None,
                SW_SHOWNORMAL,
            );
            if res.0 as usize > 32 {
                std::process::exit(0);
            }
        }
    }
}

pub(crate) fn load_ico_pair(bytes: &[u8]) -> (Option<HICON>, Option<HICON>) {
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
        let size = u32::from_le_bytes([bytes[off + 8], bytes[off + 9], bytes[off + 10], bytes[off + 11]]) as usize;
        let data_off = u32::from_le_bytes([bytes[off + 12], bytes[off + 13], bytes[off + 14], bytes[off + 15]]) as usize;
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
            CreateIconFromResourceEx(&bytes[off..off + len], true, 0x0003_0000, sz, sz, LR_DEFAULTCOLOR).ok()
        }
    };
    (create(best_16, 16), create(best_32, 32))
}

unsafe extern "system" fn edit_subclass_proc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    ref_data: usize,
) -> LRESULT {
    let parent = HWND(ref_data as *mut _);
    match umsg {
        WM_KEYDOWN => {
            if wparam.0 == VK_RETURN.0 as usize {
                let _ = PostMessageW(Some(parent), WM_APP_MODAL_SUBMIT, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            }
            if wparam.0 == VK_ESCAPE.0 as usize {
                let _ = PostMessageW(Some(parent), WM_APP_MODAL_CANCEL, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            }
            if wparam.0 == VK_A.0 as usize && (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 {
                SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                return LRESULT(0);
            }
        }
        WM_CHAR => {
            if wparam.0 == '\r' as usize || wparam.0 == '\n' as usize || wparam.0 == 0x1B || wparam.0 == 1 {
                return LRESULT(0);
            }
        }
        _ => {}
    }
    DefSubclassProc(hwnd, umsg, wparam, lparam)
}

unsafe extern "system" fn pw_edit_subclass_proc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    ref_data: usize,
) -> LRESULT {
    let parent = HWND(ref_data as *mut _);
    match umsg {
        WM_KEYDOWN => {
            if wparam.0 == VK_RETURN.0 as usize {
                let _ = PostMessageW(Some(parent), WM_APP_PW_SUBMIT, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            }
            if wparam.0 == VK_ESCAPE.0 as usize {
                let _ = PostMessageW(Some(parent), WM_APP_PW_CANCEL, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            }
            if wparam.0 == VK_A.0 as usize && (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 {
                SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                return LRESULT(0);
            }
        }
        WM_CHAR => {
            if wparam.0 == '\r' as usize || wparam.0 == '\n' as usize || wparam.0 == 0x1B || wparam.0 == 1 {
                return LRESULT(0);
            }
        }
        _ => {}
    }
    DefSubclassProc(hwnd, umsg, wparam, lparam)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(res) = chrome::handle_pre_init_nc_message(hwnd, msg, wparam, lparam) {
        if msg == WM_NCACTIVATE {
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
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let cell = &*ptr;

    match msg {
        WM_NCHITTEST => {
            if let Some(res) = chrome::handle_nchittest(hwnd, lparam, WINDOW_WIDTH) {
                return res;
            }
        }
        WM_ACTIVATE => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.chrome.is_active = (wparam.0 & 0xFFFF) != 0;
                ctrl.request_repaint();
            }
            return LRESULT(0);
        }
        WM_NCMOUSEMOVE => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                if ctrl.chrome.handle_nc_mouse_move() {
                    ctrl.request_repaint();
                }
            }
        }
        WM_CAPTURECHANGED => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                if ctrl.chrome.handle_capture_changed() {
                    ctrl.request_repaint();
                }
            }
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            {
                let mut ctrl = cell.borrow_mut();
                let state = &ctrl.state as *const UiState;
                let chrome_state = &ctrl.chrome as *const chrome::ChromeState;
                ctrl.renderer.paint(&*state, &*chrome_state);
            }
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        WM_SIZE => {
            cell.borrow_mut().renderer.resize();
            return LRESULT(0);
        }
        WM_CTLCOLOREDIT => {
            let ctrl = cell.borrow();
            let hdc = HDC(wparam.0 as *mut _);
            SetTextColor(hdc, COLORREF(0x00FFFFFF));
            SetBkColor(hdc, COLORREF(0x00242424));
            return LRESULT(ctrl.edit_bg_brush.0 as isize);
        }
        WM_SETCURSOR => {
            let hit_code = (lparam.0 & 0xFFFF) as u16;
            if hit_code == 1 {
                let ctrl = cell.borrow();
                let cursor_id = if ctrl.chrome.hover != chrome::ChromeHit::None {
                    IDC_ARROW
                } else if ctrl.is_pointer_target(ctrl.state.hover_target) {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                if let Ok(cur) = LoadCursorW(None, cursor_id) {
                    SetCursor(Some(cur));
                }
                return LRESULT(1);
            }
        }
        WM_MOUSEMOVE => {
            let mut ctrl = cell.borrow_mut();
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
            let (raw_x, raw_y) = ctrl.dip_from_lparam(lparam);
            if ctrl.state.scroll_dragging {
                let y = raw_y - chrome::TITLEBAR_HEIGHT;
                let pl = ctrl.state.compute_popup_layout();
                if pl.max_scroll > 0.0 {
                    let thumb_h = pl.scroll_thumb_rect.bottom - pl.scroll_thumb_rect.top;
                    let track_h = (pl.list_rect.bottom - pl.list_rect.top - thumb_h).max(1.0);
                    let top = (y - ctrl.state.scroll_drag_offset_y - pl.list_rect.top).clamp(0.0, track_h);
                    let scroll = (top / track_h) * pl.max_scroll;
                    ctrl.state.queue_scroll_y = scroll;
                    ctrl.state.queue_scroll_target_y = scroll;
                    ctrl.request_repaint();
                }
            } else {
                let (consumed, chrome_changed) =
                    ctrl.chrome.handle_mouse_move(hwnd, raw_x, raw_y, WINDOW_WIDTH);
                if consumed || raw_y < chrome::TITLEBAR_HEIGHT {
                    let inner_changed = ctrl.state.hover_target != HitTarget::None;
                    if inner_changed {
                        if matches!(
                            ctrl.state.hover_target,
                            HitTarget::GlobalProgress
                                | HitTarget::PopupQueue
                                | HitTarget::BtnFollow
                                | HitTarget::QueueScrollbar
                        ) {
                            ctrl.schedule_close_queue_popup(false);
                        }
                        ctrl.state.hover_target = HitTarget::None;
                    }
                    if chrome_changed || inner_changed {
                        ctrl.request_repaint();
                    }
                } else {
                    if chrome_changed {
                        ctrl.request_repaint();
                    }
                    ctrl.update_hover(raw_x, raw_y - chrome::TITLEBAR_HEIGHT);
                }
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            let mut ctrl = cell.borrow_mut();
            ctrl.tracking_mouse = false;
            let mut repaint = ctrl.chrome.handle_mouse_leave();
            if ctrl.state.hover_target != HitTarget::None {
                if matches!(
                    ctrl.state.hover_target,
                    HitTarget::GlobalProgress
                        | HitTarget::PopupQueue
                        | HitTarget::BtnFollow
                        | HitTarget::QueueScrollbar
                ) {
                    ctrl.schedule_close_queue_popup(false);
                }
                ctrl.state.hover_target = HitTarget::None;
                repaint = true;
            }
            if repaint {
                ctrl.request_repaint();
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let (chrome_consumed, should_capture) = {
                let mut ctrl = cell.borrow_mut();
                let (raw_x, raw_y) = ctrl.dip_from_lparam(lparam);
                if ctrl.chrome.handle_lbutton_down(hwnd, raw_x, raw_y, WINDOW_WIDTH) {
                    (true, false)
                } else if raw_y < chrome::TITLEBAR_HEIGHT {
                    (true, false)
                } else {
                    let (x, y) = (raw_x, raw_y - chrome::TITLEBAR_HEIGHT);
                    let target = ctrl.hit_test(x, y);
                    ctrl.state.active_target = target;
                    if target == HitTarget::QueueScrollbar {
                        let pl = ctrl.state.compute_popup_layout();
                        if pt_in_rect(&pl.scroll_thumb_rect, x, y) {
                            ctrl.state.scroll_drag_offset_y = y - pl.scroll_thumb_rect.top;
                        } else {
                            let thumb_h = pl.scroll_thumb_rect.bottom - pl.scroll_thumb_rect.top;
                            ctrl.state.scroll_drag_offset_y = thumb_h * 0.5;
                            let _ = ctrl.handle_click(HitTarget::QueueScrollbar, x, y);
                        }
                        ctrl.state.scroll_dragging = true;
                    }
                    ctrl.request_repaint();
                    (false, true)
                }
            };
            if !chrome_consumed && should_capture {
                SetCapture(hwnd);
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let chrome_action = {
                let mut ctrl = cell.borrow_mut();
                let (raw_x, raw_y) = ctrl.dip_from_lparam(lparam);
                let (consumed, action) =
                    ctrl.chrome.handle_lbutton_up(hwnd, raw_x, raw_y, WINDOW_WIDTH);
                if consumed {
                    Some(action)
                } else {
                    None
                }
            };
            if let Some(action) = chrome_action {
                if let Some(hit) = action {
                    chrome::execute_action(hwnd, hit);
                }
                return LRESULT(0);
            }
            let _ = ReleaseCapture();
            let pending = {
                let mut ctrl = cell.borrow_mut();
                let was_dragging = ctrl.state.scroll_dragging;
                ctrl.state.scroll_dragging = false;
                let active = ctrl.state.active_target;
                ctrl.state.active_target = HitTarget::None;
                let action = if !was_dragging && active != HitTarget::None {
                    let (raw_x, raw_y) = ctrl.dip_from_lparam(lparam);
                    let (x, y) = (raw_x, raw_y - chrome::TITLEBAR_HEIGHT);
                    if raw_y >= chrome::TITLEBAR_HEIGHT && ctrl.hit_test(x, y) == active {
                        ctrl.handle_click(active, x, y)
                    } else {
                        None
                    }
                } else {
                    None
                };
                ctrl.request_repaint();
                action
            };
            flush_taskbar(hwnd);
            if let Some(action) = pending {
                run_pending_action(hwnd, cell, action);
            }
            return LRESULT(0);
        }
        WM_RBUTTONDOWN => {
            let should_capture = {
                let mut ctrl = cell.borrow_mut();
                let (raw_x, raw_y) = ctrl.dip_from_lparam(lparam);
                if raw_y < chrome::TITLEBAR_HEIGHT {
                    false
                } else {
                    let target = ctrl.hit_test(raw_x, raw_y - chrome::TITLEBAR_HEIGHT);
                    let capture =
                        matches!(target, HitTarget::BtnFolderZip | HitTarget::BtnFolderUnzip);
                    ctrl.active_right_target = if capture { target } else { HitTarget::None };
                    capture
                }
            };
            if should_capture {
                SetCapture(hwnd);
            }
            return LRESULT(0);
        }
        WM_RBUTTONUP => {
            let active_right = {
                let mut ctrl = cell.borrow_mut();
                let active = ctrl.active_right_target;
                ctrl.active_right_target = HitTarget::None;
                if active != HitTarget::None {
                    let (raw_x, raw_y) = ctrl.dip_from_lparam(lparam);
                    if raw_y >= chrome::TITLEBAR_HEIGHT
                        && ctrl.hit_test(raw_x, raw_y - chrome::TITLEBAR_HEIGHT) == active
                    {
                        let cleared = match active {
                            HitTarget::BtnFolderZip => ctrl.state.custom_zip_dest.take().is_some(),
                            HitTarget::BtnFolderUnzip => {
                                ctrl.state.custom_unzip_dest.take().is_some()
                            }
                            _ => false,
                        };
                        if cleared {
                            ctrl.request_repaint();
                        }
                    }
                }
                active
            };
            if active_right != HitTarget::None {
                let _ = ReleaseCapture();
            }
            return LRESULT(0);
        }
        WM_MOUSEWHEEL => {
            let mut ctrl = cell.borrow_mut();
            if ctrl.state.popup_open || ctrl.state.popup_alpha > 0.05 {
                let pl = ctrl.state.compute_popup_layout();
                if pl.max_scroll > 0.0 {
                    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
                    let next = (ctrl.state.queue_scroll_target_y - delta * 36.0).clamp(0.0, pl.max_scroll);
                    ctrl.state.queue_scroll_target_y = next;
                    ctrl.state.queue_scroll_y = next;
                    ctrl.request_repaint();
                }
            }
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            let pending = {
                let mut ctrl = cell.borrow_mut();
                if wparam.0 == VK_ESCAPE.0 as usize {
                    if ctrl.state.single_zip_modal.visible {
                        ctrl.handle_modal_cancel()
                    } else if ctrl.state.password_modal.visible {
                        ctrl.handle_pw_cancel()
                    } else if ctrl.state.portable_modal.visible {
                        ctrl.state.portable_modal.visible = false;
                        ctrl.request_repaint();
                        None
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            flush_taskbar(hwnd);
            if let Some(action) = pending {
                run_pending_action(hwnd, cell, action);
            }
            return LRESULT(0);
        }
        WM_TIMER => {
            let mut sync_taskbar = false;
            {
                let mut ctrl = cell.borrow_mut();
                match wparam.0 {
                    TIMER_ANIM => ctrl.tick_animations(),
                    TIMER_BADGE_HIDE => {
                        let _ = KillTimer(Some(hwnd), TIMER_BADGE_HIDE);
                        if !ctrl.state.is_operation_running {
                            ctrl.state.badge_visible = false;
                            ctrl.state.target_byte_ratio = 0.0;
                            ctrl.state.target_file_ratio = 0.0;
                            ctrl.state.anim_byte_ratio = 0.0;
                            ctrl.state.anim_file_ratio = 0.0;
                            ctrl.taskbar.clear();
                            sync_taskbar = true;
                            ctrl.sync_anim_timer();
                            ctrl.request_repaint();
                        }
                    }
                    TIMER_POPUP_CLOSE => {
                        let _ = KillTimer(Some(hwnd), TIMER_POPUP_CLOSE);
                        if !ctrl.state.popup_pinned {
                            ctrl.state.popup_open = false;
                            ctrl.sync_anim_timer();
                            ctrl.request_repaint();
                        }
                    }
                    _ => {}
                }
            }
            if sync_taskbar {
                flush_taskbar(hwnd);
            }
            return LRESULT(0);
        }
        WM_APP_EVENT => {
            let actions = cell.borrow_mut().drain_events();
            flush_taskbar(hwnd);
            for action in actions {
                run_pending_action(hwnd, cell, action);
            }
            return LRESULT(0);
        }
        WM_APP_MODAL_SUBMIT => {
            let pending = cell.borrow_mut().handle_modal_submit();
            flush_taskbar(hwnd);
            if let Some(action) = pending {
                run_pending_action(hwnd, cell, action);
            }
            return LRESULT(0);
        }
        WM_APP_MODAL_CANCEL => {
            let pending = cell.borrow_mut().handle_modal_cancel();
            if let Some(action) = pending {
                run_pending_action(hwnd, cell, action);
            }
            return LRESULT(0);
        }
        WM_APP_PW_SUBMIT => {
            let pending = cell.borrow_mut().handle_pw_submit();
            flush_taskbar(hwnd);
            if let Some(action) = pending {
                run_pending_action(hwnd, cell, action);
            }
            return LRESULT(0);
        }
        WM_APP_PW_CANCEL => {
            let pending = cell.borrow_mut().handle_pw_cancel();
            flush_taskbar(hwnd);
            if let Some(action) = pending {
                run_pending_action(hwnd, cell, action);
            }
            return LRESULT(0);
        }
        WM_CLOSE => {
            let ctrl = cell.borrow();
            if let Some(token) = &ctrl.cancel_token {
                token.cancel();
            }
            drop(ctrl);
            default_apps_win::close_default_apps_if_open();
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }
        WM_DESTROY => {
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut RefCell<AppController>;
            if !ptr.is_null() {
                let boxed = Box::from_raw(ptr);
                let ctrl = boxed.into_inner();
                let _ = DeleteObject(ctrl.edit_bg_brush.into());
                if let Some(f) = ctrl.edit_font {
                    let _ = DeleteObject(f.into());
                }
                if let Some(f) = ctrl.pw_edit_font {
                    let _ = DeleteObject(f.into());
                }
                let _ = DeleteObject(ctrl.bg_brush.into());
                if let Some(ic) = ctrl.icon_small {
                    let _ = DestroyIcon(ic);
                }
                if let Some(ic) = ctrl.icon_big {
                    let _ = DestroyIcon(ic);
                }
            }
            PostQuitMessage(0);
            return LRESULT(0);
        }
        _ => {
            if taskbar::is_button_created_message(msg) {
                cell.borrow_mut().taskbar.handle_button_created_msg(msg);
                flush_taskbar(hwnd);
                return LRESULT(0);
            }
        }
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn focus_window(hwnd: HWND, always_on_top: bool) {
    if IsIconic(hwnd).as_bool() {
        let _ = ShowWindow(hwnd, SW_RESTORE);
    }
    let _ = BringWindowToTop(hwnd);
    let _ = SetForegroundWindow(hwnd);
    let _ = SetFocus(Some(hwnd));

    if GetForegroundWindow() == hwnd {
        return;
    }

    let fg_hwnd = GetForegroundWindow();
    let fg_tid = if !fg_hwnd.is_invalid() {
        GetWindowThreadProcessId(fg_hwnd, None)
    } else {
        0
    };
    let cur_tid = GetCurrentThreadId();
    let attached =
        fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();

    if !always_on_top {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_NOTOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE,
        );
    }
    let _ = BringWindowToTop(hwnd);
    let _ = SetForegroundWindow(hwnd);
    let _ = SetFocus(Some(hwnd));

    if attached {
        let _ = AttachThreadInput(cur_tid, fg_tid, false);
    }
}

fn main() {
    let (quick_open_paths, focus_flag) = match cli::resolve_launch_mode() {
        Ok(cli::ResolvedLaunch::MainGui { focus }) => (None, focus),
        Ok(cli::ResolvedLaunch::QuickOpen(paths)) => (Some(paths), false),
        Err(code) => std::process::exit(code),
    };

    std::panic::set_hook(Box::new(|info| {
        let msg = format!("ArchiveHelper encountered a fatal error:\n\n{}\n", info);
        if let Ok(app_data) = std::env::var("APPDATA") {
            let log_dir = std::path::PathBuf::from(app_data).join("ArchiveHelper");
            let _ = std::fs::create_dir_all(&log_dir);
            let _ = std::fs::write(log_dir.join("crash.log"), &msg);
        }
        let title = HSTRING::from("Archive Helper Error");
        let text = HSTRING::from(&msg);
        unsafe {
            MessageBoxW(None, &text, &title, MB_OK | MB_ICONERROR);
        }
    }));

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    if let Some(paths) = quick_open_paths {
        quick_open::run_quick_open_window(paths);
        return;
    }

    let focus_on_launch = focus_flag || updater::has_portable_update_backup();
    let settings = AppSettings::load();
    let is_admin = unsafe { IsUserAnAdmin().as_bool() };

    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap();
        let bg_brush = CreateSolidBrush(COLORREF(0x00161616));
        let edit_bg_brush = CreateSolidBrush(COLORREF(0x00242424));
        let class_name = w!("ArchiveHelperNativeClass");

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: Default::default(),
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: bg_brush,
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let ex_style = if settings.always_on_top {
            WS_EX_APPWINDOW | WS_EX_TOPMOST
        } else {
            WS_EX_APPWINDOW
        };
        let sys_dpi = GetDpiForSystem();
        let scale = if sys_dpi > 0 { sys_dpi as f32 / 96.0 } else { 1.0 };

        let win_w = (WINDOW_WIDTH * scale).round() as i32;
        let win_h = ((WINDOW_HEIGHT + chrome::TITLEBAR_HEIGHT) * scale).round() as i32;

        let mut x = CW_USEDEFAULT;
        let mut y = CW_USEDEFAULT;
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut mi).as_bool() {
            let work = mi.rcWork;
            x = work.left + ((work.right - work.left) - win_w) / 2;
            y = work.top + ((work.bottom - work.top) - win_h) / 2;
        }

        let hwnd = CreateWindowExW(
            ex_style,
            class_name,
            w!("Archive Helper"),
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
        .expect("Failed to create window");

        let rounded_corners = chrome::apply_window_frame(hwnd);

        let (icon_small, icon_big) = load_ico_pair(ICON_ICO);
        if let Some(ic) = icon_small {
            SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(ic.0 as isize)));
        }
        if let Some(ic) = icon_big {
            SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(ic.0 as isize)));
        }

        let renderer = Renderer::new(hwnd).expect("Failed to initialize Direct2D");
        let start_always_on_top = settings.always_on_top;
        let mut state = UiState::new(settings, is_admin);
        state.checkboxes = renderer.compute_checkbox_layouts();
        let (pw_save_full_rect, pw_save_box_rect) = renderer.compute_password_save_rects();
        state.password_modal.save_full_rect = pw_save_full_rect;
        state.password_modal.save_box_rect = pw_save_box_rect;

        let (event_tx, event_rx) = mpsc::channel();
        let sink = make_event_sink(event_tx, hwnd.0 as isize, WM_APP_EVENT);

        let controller = Box::new(RefCell::new(AppController {
            hwnd,
            edit_hwnd: None,
            pw_edit_hwnd: None,
            edit_bg_brush,
            edit_font: None,
            pw_edit_font: None,
            bg_brush,
            renderer,
            state,
            event_rx,
            sink: sink.clone(),
            updater: None,
            cancel_token: None,
            tracking_mouse: false,
            active_right_target: HitTarget::None,
            anim_timer_active: false,
            taskbar: TaskbarProgress::new(hwnd),
            chrome: chrome::ChromeState::new("Archive Helper", rounded_corners),
            icon_small,
            icon_big,
        }));

        let controller_ptr = Box::into_raw(controller);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, controller_ptr as isize);

        // Reveal and synchronously paint the first frame with zero white flash
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
        if start_always_on_top {
            let flags = if focus_on_launch {
                SWP_NOMOVE | SWP_NOSIZE
            } else {
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE
            };
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        }
        if focus_on_launch {
            focus_window(hwnd, start_always_on_top);
        }

        // Initialize OLE drag-and-drop and background updater AFTER the window is painted
        let _ = OleInitialize(None);
        let drop_target: IDropTarget = NativeDropTarget::new(hwnd, sink.clone()).into();
        let _ = RegisterDragDrop(hwnd, &drop_target);
        (*controller_ptr).borrow_mut().updater = Some(UpdaterManager::new(sink));

        std::thread::spawn(|| {
            updater::cleanup_portable_update_artifacts();
            let cleaned = archive_helper_core::cleanup_orphaned_temp_files();
            if !cleaned.is_empty() {
                eprintln!(
                    "Cleaned up {} orphaned temporary file(s) from previous session",
                    cleaned.len()
                );
            }
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, GWL_EXSTYLE, GWL_STYLE, WS_EX_TOPMOST, WS_VISIBLE,
    };

    fn has_visible_style(hwnd: HWND) -> bool {
        let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
        (style & WS_VISIBLE.0) != 0
    }

    fn make_lparam(x: i32, y: i32) -> LPARAM {
        LPARAM((((y as u32) & 0xFFFF) << 16 | ((x as u32) & 0xFFFF)) as isize)
    }

    fn create_test_window(always_on_top: bool, single_folder_zip: bool) -> (HWND, *mut RefCell<AppController>, mpsc::Sender<AppEvent>) {
        unsafe {
            let hinstance = GetModuleHandleW(None).unwrap();
            let class_name = w!("ArchiveHelperTestWindowClass");
            let bg_brush = CreateSolidBrush(COLORREF(0x00161616));
            let edit_bg_brush = CreateSolidBrush(COLORREF(0x00242424));
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: bg_brush,
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
            let ex_style = if always_on_top {
                WS_EX_APPWINDOW | WS_EX_TOPMOST
            } else {
                WS_EX_APPWINDOW
            };
            let hwnd = CreateWindowExW(
                ex_style,
                class_name,
                w!("Archive Helper Test"),
                style,
                0,
                0,
                654,
                350,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
            .expect("create test window");

            let renderer = Renderer::new(hwnd).expect("init renderer");
            let mut settings = AppSettings::default();
            settings.always_on_top = always_on_top;
            settings.single_folder_zip = single_folder_zip;
            settings.delete_zip = false;
            let mut state = UiState::new(settings, false);
            state.checkboxes = renderer.compute_checkbox_layouts();
            let (pw_save_full_rect, pw_save_box_rect) = renderer.compute_password_save_rects();
            state.password_modal.save_full_rect = pw_save_full_rect;
            state.password_modal.save_box_rect = pw_save_box_rect;

            let (tx, rx) = mpsc::channel();
            let sink = make_event_sink(tx.clone(), hwnd.0 as isize, WM_APP_EVENT);
            let controller = Box::into_raw(Box::new(RefCell::new(AppController {
                hwnd,
                edit_hwnd: None,
                pw_edit_hwnd: None,
                edit_bg_brush,
                edit_font: None,
                pw_edit_font: None,
                bg_brush,
                renderer,
                state,
                event_rx: rx,
                sink,
                updater: None,
                cancel_token: None,
                tracking_mouse: false,
                active_right_target: HitTarget::None,
                anim_timer_active: false,
                taskbar: TaskbarProgress::new(hwnd),
                chrome: chrome::ChromeState::new("Archive Helper Test", false),
                icon_small: None,
                icon_big: None,
            })));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, controller as isize);
            let _ = ShowWindow(hwnd, SW_HIDE);
            (hwnd, controller, tx)
        }
    }

    fn destroy_test_window(hwnd: HWND) {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn test_always_on_top_ex_style_on_create() {
        let (hwnd_on, _, _) = create_test_window(true, false);
        let ex_on = unsafe { GetWindowLongW(hwnd_on, GWL_EXSTYLE) } as u32;
        assert_ne!(ex_on & WS_EX_TOPMOST.0, 0, "expected WS_EX_TOPMOST when always_on_top=true");
        destroy_test_window(hwnd_on);

        let (hwnd_off, _, _) = create_test_window(false, false);
        let ex_off = unsafe { GetWindowLongW(hwnd_off, GWL_EXSTYLE) } as u32;
        assert_eq!(ex_off & WS_EX_TOPMOST.0, 0, "expected no WS_EX_TOPMOST when always_on_top=false");
        destroy_test_window(hwnd_off);
    }

    #[test]
    fn test_drag_drop_single_zip_modal_no_refcell_panic() {
        let (hwnd, ptr, tx) = create_test_window(false, true);
        let test_dir = std::path::Path::new(r"D:\!ARCHIVEHELPERTESTING");
        let paths: Vec<String> = if test_dir.exists() {
            std::fs::read_dir(test_dir)
                .unwrap()
                .filter_map(|e| e.ok().map(|e| e.path().to_string_lossy().to_string()))
                .collect()
        } else {
            vec![r"C:\Temp\folder_a".to_string(), r"C:\Temp\folder_b".to_string()]
        };
        assert!(paths.len() >= 2);

        tx.send(AppEvent::DragDrop {
            paths,
            x: 150.0,
            y: 130.0,
        })
        .unwrap();

        unsafe {
            // Dispatches AppEvent::DragDrop -> OpenEdit -> ShowWindow/SetFocus -> WM_CTLCOLOREDIT
            SendMessageW(hwnd, WM_APP_EVENT, Some(WPARAM(0)), Some(LPARAM(0)));

            let edit_hwnd = (*ptr).borrow().edit_hwnd.expect("edit control should be created");
            assert!(has_visible_style(edit_hwnd), "edit control should be visible");
            assert!((*ptr).borrow().state.single_zip_modal.visible);

            // Verify invalid name re-opens edit without RefCell panic
            let bad = HSTRING::from("bad/name");
            let _ = SetWindowTextW(edit_hwnd, &bad);
            SendMessageW(hwnd, WM_APP_MODAL_SUBMIT, Some(WPARAM(0)), Some(LPARAM(0)));
            assert!((*ptr).borrow().state.single_zip_modal.show_validation_error);
            assert!(has_visible_style(edit_hwnd));

            // Verify Escape closes modal cleanly without RefCell panic
            SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(VK_ESCAPE.0 as usize)), Some(LPARAM(0)));
            assert!(!(*ptr).borrow().state.single_zip_modal.visible);
            assert!(!has_visible_style(edit_hwnd));
        }

        destroy_test_window(hwnd);
    }

    #[test]
    fn test_right_click_clears_custom_destinations() {
        let (hwnd, ptr, _) = create_test_window(false, false);
        unsafe {
            let scale = (*ptr).borrow().dpi_scale();
            let lp_zip = make_lparam(
                (282.0 * scale).round() as i32,
                ((56.0 + chrome::TITLEBAR_HEIGHT) * scale).round() as i32,
            );
            let lp_unzip = make_lparam(
                (372.0 * scale).round() as i32,
                ((56.0 + chrome::TITLEBAR_HEIGHT) * scale).round() as i32,
            );
            let lp_card = make_lparam(
                (150.0 * scale).round() as i32,
                ((130.0 + chrome::TITLEBAR_HEIGHT) * scale).round() as i32,
            );

            {
                let mut ctrl = (*ptr).borrow_mut();
                ctrl.state.custom_zip_dest = Some(r"C:\OutZip".to_string());
                ctrl.state.custom_unzip_dest = Some(r"C:\OutUnzip".to_string());
            }

            // Right-clicking outside does not clear either destination
            SendMessageW(hwnd, WM_RBUTTONDOWN, Some(WPARAM(0)), Some(lp_card));
            SendMessageW(hwnd, WM_RBUTTONUP, Some(WPARAM(0)), Some(lp_card));
            assert!((*ptr).borrow().state.custom_zip_dest.is_some());
            assert!((*ptr).borrow().state.custom_unzip_dest.is_some());

            // Pressing on zip button and releasing outside does not clear
            SendMessageW(hwnd, WM_RBUTTONDOWN, Some(WPARAM(0)), Some(lp_zip));
            SendMessageW(hwnd, WM_RBUTTONUP, Some(WPARAM(0)), Some(lp_card));
            assert!((*ptr).borrow().state.custom_zip_dest.is_some());
            assert!((*ptr).borrow().state.custom_unzip_dest.is_some());

            // Right-clicking zip folder button clears only zip destination
            SendMessageW(hwnd, WM_RBUTTONDOWN, Some(WPARAM(0)), Some(lp_zip));
            SendMessageW(hwnd, WM_RBUTTONUP, Some(WPARAM(0)), Some(lp_zip));
            assert!((*ptr).borrow().state.custom_zip_dest.is_none());
            assert!((*ptr).borrow().state.custom_unzip_dest.is_some());

            // Right-clicking unzip folder button clears unzip destination
            SendMessageW(hwnd, WM_RBUTTONDOWN, Some(WPARAM(0)), Some(lp_unzip));
            SendMessageW(hwnd, WM_RBUTTONUP, Some(WPARAM(0)), Some(lp_unzip));
            assert!((*ptr).borrow().state.custom_zip_dest.is_none());
            assert!((*ptr).borrow().state.custom_unzip_dest.is_none());
        }

        destroy_test_window(hwnd);
    }

    #[test]
    fn test_main_window_taskbar_progress_transitions() {
        use crate::batch::{BatchInitPayload, CompletedPayload, ProgressPayload, QueueItemInit};

        let (hwnd, ptr, tx) = create_test_window(false, false);

        unsafe {
            assert_eq!((*ptr).borrow().taskbar.desired_state(), TaskbarState::None);

            // OpInit with zero totals stays Indeterminate.
            tx.send(AppEvent::OpInit(BatchInitPayload {
                is_zip: true,
                total_items: 1,
                grand_total_bytes: 0,
                grand_total_files: 0,
                items: vec![QueueItemInit {
                    id: "item_0".to_string(),
                    name: "empty".to_string(),
                    total_bytes: 0,
                    total_files: 0,
                }],
            }))
            .unwrap();
            SendMessageW(hwnd, WM_APP_EVENT, Some(WPARAM(0)), Some(LPARAM(0)));
            assert_eq!(
                (*ptr).borrow().taskbar.desired_state(),
                TaskbarState::Indeterminate
            );

            // OpInit with byte totals moves to Normal(0).
            tx.send(AppEvent::OpInit(BatchInitPayload {
                is_zip: true,
                total_items: 1,
                grand_total_bytes: 1000,
                grand_total_files: 2,
                items: vec![QueueItemInit {
                    id: "item_0".to_string(),
                    name: "demo".to_string(),
                    total_bytes: 1000,
                    total_files: 2,
                }],
            }))
            .unwrap();
            SendMessageW(hwnd, WM_APP_EVENT, Some(WPARAM(0)), Some(LPARAM(0)));
            assert_eq!(
                (*ptr).borrow().taskbar.desired_state(),
                TaskbarState::Normal(0)
            );

            // OpProgress updates permille accurately.
            tx.send(AppEvent::OpProgress(ProgressPayload {
                id: "item_0".to_string(),
                bytes_processed: 450,
                total_bytes: 1000,
                files_processed: 1,
                total_files: 2,
                current_item_name: Some("demo".to_string()),
                item_index: 0,
            }))
            .unwrap();
            SendMessageW(hwnd, WM_APP_EVENT, Some(WPARAM(0)), Some(LPARAM(0)));
            assert_eq!(
                (*ptr).borrow().taskbar.desired_state(),
                TaskbarState::Normal(450)
            );

            // Success shows 100% until TIMER_BADGE_HIDE clears it.
            tx.send(AppEvent::OpCompleted(CompletedPayload {
                success: true,
                cancelled: false,
                is_zip: true,
                total_bytes: 1000,
                total_files: 2,
                items_completed: 1,
                total_items: 1,
                error_message: None,
            }))
            .unwrap();
            SendMessageW(hwnd, WM_APP_EVENT, Some(WPARAM(0)), Some(LPARAM(0)));
            assert_eq!(
                (*ptr).borrow().taskbar.desired_state(),
                TaskbarState::Normal(PROGRESS_TOTAL)
            );

            SendMessageW(hwnd, WM_TIMER, Some(WPARAM(TIMER_BADGE_HIDE)), Some(LPARAM(0)));
            assert_eq!((*ptr).borrow().taskbar.desired_state(), TaskbarState::None);

            // Error at 0% shows full red Error(PROGRESS_TOTAL).
            tx.send(AppEvent::OpInit(BatchInitPayload {
                is_zip: false,
                total_items: 1,
                grand_total_bytes: 1000,
                grand_total_files: 1,
                items: vec![QueueItemInit {
                    id: "item_0".to_string(),
                    name: "bad0.zip".to_string(),
                    total_bytes: 1000,
                    total_files: 1,
                }],
            }))
            .unwrap();
            tx.send(AppEvent::OpCompleted(CompletedPayload {
                success: false,
                cancelled: false,
                is_zip: false,
                total_bytes: 0,
                total_files: 0,
                items_completed: 0,
                total_items: 1,
                error_message: Some("early boom".to_string()),
            }))
            .unwrap();
            SendMessageW(hwnd, WM_APP_EVENT, Some(WPARAM(0)), Some(LPARAM(0)));
            assert_eq!(
                (*ptr).borrow().taskbar.desired_state(),
                TaskbarState::Error(PROGRESS_TOTAL)
            );

            // Error mid-op keeps progress value.
            tx.send(AppEvent::OpInit(BatchInitPayload {
                is_zip: false,
                total_items: 1,
                grand_total_bytes: 1000,
                grand_total_files: 1,
                items: vec![QueueItemInit {
                    id: "item_0".to_string(),
                    name: "bad.zip".to_string(),
                    total_bytes: 1000,
                    total_files: 1,
                }],
            }))
            .unwrap();
            tx.send(AppEvent::OpProgress(ProgressPayload {
                id: "item_0".to_string(),
                bytes_processed: 300,
                total_bytes: 1000,
                files_processed: 0,
                total_files: 1,
                current_item_name: Some("bad.zip".to_string()),
                item_index: 0,
            }))
            .unwrap();
            tx.send(AppEvent::OpCompleted(CompletedPayload {
                success: false,
                cancelled: false,
                is_zip: false,
                total_bytes: 1000,
                total_files: 1,
                items_completed: 0,
                total_items: 1,
                error_message: Some("boom".to_string()),
            }))
            .unwrap();
            SendMessageW(hwnd, WM_APP_EVENT, Some(WPARAM(0)), Some(LPARAM(0)));
            assert_eq!(
                (*ptr).borrow().taskbar.desired_state(),
                TaskbarState::Error(300)
            );

            // Next op clears Error back to Indeterminate during scan.
            (*ptr).borrow_mut().execute_zip(vec![r"C:\Temp\folder_a".to_string()], None);
            assert_eq!(
                (*ptr).borrow().taskbar.desired_state(),
                TaskbarState::Indeterminate
            );
            if let Some(token) = &(*ptr).borrow().cancel_token {
                token.cancel();
            }
        }

        destroy_test_window(hwnd);
    }

    #[test]
    fn test_main_window_pause_resume_and_cancel_controls() {
        use crate::batch::{BatchInitPayload, CompletedPayload, ProgressPayload, QueueItemInit};

        let (hwnd, ptr, tx) = create_test_window(false, false);

        unsafe {
            let (pause_rect, cancel_rect) = operation_control_rects(false);
            let pause_x = (pause_rect.left + pause_rect.right) * 0.5;
            let pause_y = (pause_rect.top + pause_rect.bottom) * 0.5;
            let cancel_x = (cancel_rect.left + cancel_rect.right) * 0.5;
            let cancel_y = (cancel_rect.top + cancel_rect.bottom) * 0.5;

            // Idle: controls are not hit-testable.
            assert_eq!((*ptr).borrow().hit_test(pause_x, pause_y), HitTarget::None);
            assert_eq!((*ptr).borrow().hit_test(cancel_x, cancel_y), HitTarget::None);

            // Attach a live token and simulate a running op at 40%.
            let token = Arc::new(CancellationToken::new());
            (*ptr).borrow_mut().cancel_token = Some(token.clone());
            tx.send(AppEvent::OpInit(BatchInitPayload {
                is_zip: true,
                total_items: 2,
                grand_total_bytes: 1000,
                grand_total_files: 4,
                items: vec![
                    QueueItemInit {
                        id: "item_0".to_string(),
                        name: "a".to_string(),
                        total_bytes: 500,
                        total_files: 2,
                    },
                    QueueItemInit {
                        id: "item_1".to_string(),
                        name: "b".to_string(),
                        total_bytes: 500,
                        total_files: 2,
                    },
                ],
            }))
            .unwrap();
            tx.send(AppEvent::OpProgress(ProgressPayload {
                id: "item_0".to_string(),
                bytes_processed: 400,
                total_bytes: 500,
                files_processed: 1,
                total_files: 2,
                current_item_name: Some("a".to_string()),
                item_index: 0,
            }))
            .unwrap();
            SendMessageW(hwnd, WM_APP_EVENT, Some(WPARAM(0)), Some(LPARAM(0)));

            assert_eq!((*ptr).borrow().hit_test(pause_x, pause_y), HitTarget::BtnPause);
            assert_eq!((*ptr).borrow().hit_test(cancel_x, cancel_y), HitTarget::BtnCancel);
            assert_eq!((*ptr).borrow().taskbar.desired_state(), TaskbarState::Normal(400));

            // Click pause -> token paused & taskbar switches to Paused(400).
            (*ptr).borrow_mut().handle_click(HitTarget::BtnPause, pause_x, pause_y);
            assert!(token.is_paused());
            assert!((*ptr).borrow().state.is_paused);
            assert_eq!((*ptr).borrow().taskbar.desired_state(), TaskbarState::Paused(400));

            // In-flight progress while paused keeps taskbar in Paused state.
            tx.send(AppEvent::OpProgress(ProgressPayload {
                id: "item_0".to_string(),
                bytes_processed: 500,
                total_bytes: 500,
                files_processed: 2,
                total_files: 2,
                current_item_name: Some("a".to_string()),
                item_index: 0,
            }))
            .unwrap();
            SendMessageW(hwnd, WM_APP_EVENT, Some(WPARAM(0)), Some(LPARAM(0)));
            assert_eq!((*ptr).borrow().taskbar.desired_state(), TaskbarState::Paused(500));

            // Click pause again -> resume.
            (*ptr).borrow_mut().handle_click(HitTarget::BtnPause, pause_x, pause_y);
            assert!(!token.is_paused());
            assert!(!(*ptr).borrow().state.is_paused);
            assert_eq!((*ptr).borrow().taskbar.desired_state(), TaskbarState::Normal(500));

            // Pause then cancel -> unpauses, cancels token, enters cancelling state.
            (*ptr).borrow_mut().handle_click(HitTarget::BtnPause, pause_x, pause_y);
            (*ptr).borrow_mut().handle_click(HitTarget::BtnCancel, cancel_x, cancel_y);
            assert!(token.is_cancelled());
            assert!(!token.is_paused());
            assert!(!(*ptr).borrow().state.is_paused);
            assert!((*ptr).borrow().state.is_cancelling);
            assert!(!(*ptr).borrow().is_pointer_target(HitTarget::BtnPause));
            assert!(!(*ptr).borrow().is_pointer_target(HitTarget::BtnCancel));

            // OpCompleted(cancelled=true) clears controls, sets "Cancelled", clears taskbar.
            tx.send(AppEvent::OpCompleted(CompletedPayload {
                success: false,
                cancelled: true,
                is_zip: true,
                total_bytes: 500,
                total_files: 2,
                items_completed: 1,
                total_items: 2,
                error_message: Some("Operation cancelled".to_string()),
            }))
            .unwrap();
            SendMessageW(hwnd, WM_APP_EVENT, Some(WPARAM(0)), Some(LPARAM(0)));
            {
                let ctrl = (*ptr).borrow();
                assert!(!ctrl.state.is_operation_running);
                assert!(!ctrl.state.is_paused);
                assert!(!ctrl.state.is_cancelling);
                assert!(ctrl.cancel_token.is_none());
                assert_eq!(ctrl.state.counter_text, "Cancelled (1/2)");
                assert_eq!(ctrl.taskbar.desired_state(), TaskbarState::None);
                assert!(ctrl.state.queue_items.iter().all(|q| q.completed && q.cancelled));
            }
        }

        destroy_test_window(hwnd);
    }
}
