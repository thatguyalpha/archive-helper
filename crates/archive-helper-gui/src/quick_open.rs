use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::Instant;

use archive_helper_core::progress::CancellationToken;
use archive_helper_core::{
    detect_archive_format, inspect_archive, recommended_batch_concurrency_for_op, ArchiveError,
    BatchCoordinator, BatchTask, BatchTaskResult, UnzipOptions,
};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1PathGeometry,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINE_JOIN_ROUND,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteInlineObject, IDWriteTextFormat,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, GetMonitorInfoW,
    InvalidateRect, MonitorFromPoint, SetBkColor, SetTextColor, UpdateWindow, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, FF_DONTCARE, HBRUSH, HDC, HFONT,
    MONITORINFO, MONITOR_DEFAULTTOPRIMARY, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{EM_SETSEL, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE,
    TRACKMOUSEEVENT, VK_A, VK_CONTROL, VK_D, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RETURN, VK_RWIN,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, GetClientRect,
    GetCursorPos, GetMessageW, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW,
    KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW, SendMessageW,
    SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    TranslateMessage, CW_USEDEFAULT, ES_AUTOHSCROLL, ES_PASSWORD, GWLP_USERDATA, HICON, ICON_BIG,
    ICON_SMALL, IDC_ARROW, IDC_HAND, MSG, SWP_NOZORDER, SW_HIDE, SW_SHOW, WM_ACTIVATE, WM_APP,
    WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_CTLCOLOREDIT, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCACTIVATE, WM_NCHITTEST, WM_NCMOUSEMOVE,
    WM_PAINT, WM_SETCURSOR, WM_SETFONT, WM_SETICON, WM_SIZE, WM_TIMER, WINDOW_STYLE, WNDCLASSEXW,
    WS_CAPTION, WS_CHILD, WS_EX_APPWINDOW, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP,
};
use windows_core::{w, BOOL, HSTRING, PCWSTR};
use windows_numerics::Matrix3x2;

use crate::chrome::{self, ChromeHit, ChromeState};
use crate::default_apps_win::{close_default_apps_if_open, open_or_focus_default_apps};
use crate::icon_cache::{draw_bitmap_in_rect, D2dIconCache};
use crate::managers::{
    detect_installed_managers, launch_with_manager, open_in_file_manager, resolve_desired_manager,
    ArchiveManager,
};
use crate::settings::{AppSettings, QuickOpenCache};
use crate::svg_path::build_svg_path_geometry;
use crate::taskbar::{ratio_to_permille, TaskbarProgress, TaskbarState, PROGRESS_TOTAL};
use crate::ui_types::{format_bytes, pt_in_rect, rect, rgb, rgba};

const ICON_ICO: &[u8] = include_bytes!("../icons/icon.ico");
const QO_WIDTH: f32 = 376.0;
const QO_HEIGHT: f32 = 228.0;

const WM_QO_EVENT: u32 = WM_APP + 30;
const WM_QO_SETTINGS_CHANGED: u32 = WM_APP + 31;
const WM_QO_PW_SUBMIT: u32 = WM_APP + 32;
const WM_QO_PW_CANCEL: u32 = WM_APP + 33;
const WM_QO_CACHE_READY: u32 = WM_APP + 34;
const TIMER_QO_ANIM: usize = 21;

const BTN_UNZIP_RECT: D2D_RECT_F = rect(16.0, 50.0, 182.0, 146.0);
const BTN_OPEN_WITH_RECT: D2D_RECT_F = rect(194.0, 50.0, 360.0, 146.0);
const BTN_PAUSE_RECT: D2D_RECT_F = rect(218.0, 188.0, 244.0, 214.0);
const BTN_CANCEL_RECT: D2D_RECT_F = rect(248.0, 188.0, 274.0, 214.0);
const BTN_SETTINGS_RECT: D2D_RECT_F = rect(278.0, 188.0, 360.0, 214.0);

const CHECKBOX_CHECK_SVG: &str = "M 2.5,7.5 L 6,11 L 13.5,3.5";
const PAUSE_SVG: &str = "M 8,5 L 8,19 M 16,5 L 16,19";
const PLAY_SVG: &str = "M 8,5.5 L 18.5,12 L 8,18.5 Z";
const CANCEL_SVG: &str = "M 7,7 L 17,17 M 17,7 L 7,17";
const GEAR_SVG: &str = "M 12,15 A 3,3 0 1 0 12,9 A 3,3 0 1 0 12,15 Z M 19.4,15 A 1.65,1.65 0 0 0 19.73,16.82 L 19.79,16.88 A 2,2 0 1 1 16.96,19.71 L 16.9,19.65 A 1.65,1.65 0 0 0 15.08,19.32 A 1.65,1.65 0 0 0 14,20.85 L 14,21 A 2,2 0 1 1 10,21 L 10,20.91 A 1.65,1.65 0 0 0 8.91,19.4 A 1.65,1.65 0 0 0 7.09,19.73 L 7.03,19.79 A 2,2 0 1 1 4.2,16.96 L 4.26,16.9 A 1.65,1.65 0 0 0 4.59,15.08 A 1.65,1.65 0 0 0 3.06,14 L 3,14 A 2,2 0 1 1 3,10 L 3.09,10 A 1.65,1.65 0 0 0 4.6,8.91 A 1.65,1.65 0 0 0 4.27,7.09 L 4.21,7.03 A 2,2 0 1 1 7.04,4.2 L 7.1,4.26 A 1.65,1.65 0 0 0 8.92,4.59 L 9,4.59 A 1.65,1.65 0 0 0 10,3.08 L 10,3 A 2,2 0 1 1 14,3 L 14,3.09 A 1.65,1.65 0 0 0 15.08,4.6 A 1.65,1.65 0 0 0 16.9,4.27 L 16.96,4.21 A 2,2 0 1 1 19.79,7.04 L 19.73,7.1 A 1.65,1.65 0 0 0 19.4,8.92 L 19.4,9 A 1.65,1.65 0 0 0 20.92,10 L 21,10 A 2,2 0 1 1 21,14 L 20.91,14 A 1.65,1.65 0 0 0 19.4,15 Z";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QoHit {
    None,
    BtnUnzip,
    BtnOpenWith,
    ChkDelete,
    ChkFast,
    ChkKeepTopDir,
    ChkKeepMtime,
    BtnPause,
    BtnCancel,
    BtnSettings,
    PwCancel,
    PwSubmit,
    PwSavePass,
}

#[derive(Clone)]
struct QoCheckbox {
    hit: QoHit,
    label: &'static str,
    full_rect: D2D_RECT_F,
    box_rect: D2D_RECT_F,
    text_x: f32,
}

enum QoAction {
    None,
    Close,
    OpenSettings,
    OpenFolderAndClose(PathBuf),
    OpenPwEdit,
    ClosePwEdit,
    FocusPwEdit,
}

enum QoEvent {
    Progress {
        bytes: u64,
        total_bytes: u64,
        files: usize,
        total_files: usize,
    },
    Done {
        open_folder: PathBuf,
    },
    PasswordNeeded {
        wrong_password: bool,
    },
    Cancelled,
    Error(String),
    CacheRefreshed {
        desired: Option<ArchiveManager>,
        icon_exe_refreshed: Option<String>,
    },
}

struct QuickOpenController {
    hwnd: HWND,
    pw_edit_hwnd: Option<HWND>,
    pw_edit_font: Option<HFONT>,
    edit_bg_brush: HBRUSH,
    bg_brush: HBRUSH,
    icon_small: Option<HICON>,
    icon_big: Option<HICON>,

    d2d_factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    rt: Option<ID2D1HwndRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    icon_cache: D2dIconCache,
    round_stroke: ID2D1StrokeStyle,
    geom_check: ID2D1PathGeometry,
    geom_gear: ID2D1PathGeometry,
    geom_pause: ID2D1PathGeometry,
    geom_play: ID2D1PathGeometry,
    geom_cancel: ID2D1PathGeometry,

    fmt_title: IDWriteTextFormat,
    fmt_badge: IDWriteTextFormat,
    fmt_format: IDWriteTextFormat,
    fmt_card: IDWriteTextFormat,
    fmt_card_sub: IDWriteTextFormat,
    fmt_chk: IDWriteTextFormat,
    fmt_small: IDWriteTextFormat,
    fmt_btn: IDWriteTextFormat,
    fmt_chrome_title: IDWriteTextFormat,
    _ellipsis: IDWriteInlineObject,

    paths: Vec<PathBuf>,
    header_label: String,
    format_badge: String,
    total_archive_size: u64,

    settings: AppSettings,
    desired_manager: Option<ArchiveManager>,
    needs_bg_manager_refresh: bool,
    bg_icon_refresh_started: bool,
    checkboxes: Vec<QoCheckbox>,

    hover: QoHit,
    active: QoHit,
    tracking_mouse: bool,
    chrome: ChromeState,

    extracting: bool,
    paused: bool,
    cancelling: bool,
    cancelled: bool,
    cancel_token: Option<Arc<CancellationToken>>,
    progress_ratio: f32,
    anim_ratio: f32,
    progress_label: String,
    error_message: Option<String>,
    highlight_open_with: bool,

    pw_modal_visible: bool,
    pw_wrong: bool,
    pw_save_checked: bool,
    pw_save_full_rect: D2D_RECT_F,
    pw_save_box_rect: D2D_RECT_F,
    last_tick: Instant,
    anim_timer_active: bool,
    taskbar: TaskbarProgress,

    evt_tx: mpsc::Sender<QoEvent>,
    evt_rx: Receiver<QoEvent>,
}

fn pw_modal_rects() -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
    let w = 340.0;
    let h = 152.0;
    let left = (QO_WIDTH - w) * 0.5;
    let top = (QO_HEIGHT - h) * 0.5;
    let box_r = rect(left, top, left + w, top + h);
    let input_r = rect(left + 16.0, top + 56.0, left + w - 16.0, top + 86.0);
    let submit_r = rect(left + w - 16.0 - 110.0, top + h - 16.0 - 28.0, left + w - 16.0, top + h - 16.0);
    let cancel_r = rect(submit_r.left - 8.0 - 68.0, submit_r.top, submit_r.left - 8.0, submit_r.bottom);
    (box_r, input_r, cancel_r, submit_r)
}

pub fn run_quick_open_window(paths: Vec<PathBuf>) {
    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap();
        let bg_brush = CreateSolidBrush(COLORREF(0x00161616));
        let edit_bg_brush = CreateSolidBrush(COLORREF(0x00242424));
        let class_name = w!("ArchiveHelperQuickOpenClass");

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(qo_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: bg_brush,
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let ex_style = WS_EX_APPWINDOW;
        let sys_dpi = GetDpiForSystem();
        let scale = if sys_dpi > 0 { sys_dpi as f32 / 96.0 } else { 1.0 };

        let win_w = (QO_WIDTH * scale).round() as i32;
        let win_h = ((QO_HEIGHT + chrome::TITLEBAR_HEIGHT) * scale).round() as i32;

        // Open on the monitor containing the user's cursor for snappy double-click feel.
        let mut cursor = POINT { x: 0, y: 0 };
        let _ = GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (x, y) = if GetMonitorInfoW(monitor, &mut mi).as_bool() {
            (
                mi.rcWork.left + ((mi.rcWork.right - mi.rcWork.left) - win_w) / 2,
                mi.rcWork.top + ((mi.rcWork.bottom - mi.rcWork.top) - win_h) / 2,
            )
        } else {
            (CW_USEDEFAULT, CW_USEDEFAULT)
        };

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
        .expect("Failed to create Quick-Open window");

        let rounded_corners = chrome::apply_window_frame(hwnd);
        let no_trans: i32 = 1;
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_TRANSITIONS_FORCEDISABLED,
            &no_trans as *const _ as _,
            std::mem::size_of::<i32>() as u32,
        );

        let (icon_small, icon_big) = crate::load_ico_pair(ICON_ICO);
        if let Some(ic) = icon_small {
            SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(ic.0 as isize)));
        }
        if let Some(ic) = icon_big {
            SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(ic.0 as isize)));
        }

        let ctrl = QuickOpenController::new(hwnd, paths, bg_brush, edit_bg_brush, icon_small, icon_big, rounded_corners)
            .expect("Failed to initialize Quick-Open UI");
        let ptr = Box::into_raw(Box::new(RefCell::new(ctrl)));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);

        // Cloak the window until Direct2D finishes painting and DWM composites the first frame,
        // preventing the blank/white flash when opening rapidly.
        let cloak_on: i32 = 1;
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_CLOAK,
            &cloak_on as *const _ as _,
            std::mem::size_of::<i32>() as u32,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = InvalidateRect(Some(hwnd), None, false);
        let _ = UpdateWindow(hwnd);
        let _ = windows::Win32::Graphics::Dwm::DwmFlush();
        let cloak_off: i32 = 0;
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_CLOAK,
            &cloak_off as *const _ as _,
            std::mem::size_of::<i32>() as u32,
        );

        // Kick off lazy background cache refresh ONLY if missing/stale.
        (*ptr).borrow_mut().maybe_spawn_bg_cache_refresh();

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

impl QuickOpenController {
    fn new(
        hwnd: HWND,
        paths: Vec<PathBuf>,
        bg_brush: HBRUSH,
        edit_bg_brush: HBRUSH,
        icon_small: Option<HICON>,
        icon_big: Option<HICON>,
        rounded_corners: bool,
    ) -> windows_core::Result<Self> {
        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let settings = AppSettings::load();
        let mut cache = QuickOpenCache::load();
        let family = if let Some(ref cached_family) = cache.ui_font_family {
            HSTRING::from(cached_family.as_str())
        } else {
            let resolved = resolve_font(&dwrite);
            cache.ui_font_family = Some(resolved.to_string());
            cache.save();
            resolved
        };

        let round_stroke = unsafe {
            d2d_factory.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    ..Default::default()
                },
                None,
            )?
        };

        let fmt_title = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_SEMI_BOLD, 14.0, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_badge = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_SEMI_BOLD, 10.5, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_format = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_BOLD, 16.0, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_card = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_SEMI_BOLD, 15.0, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_card_sub = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_NORMAL, 11.5, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_chk = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_NORMAL, 12.0, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_small = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_NORMAL, 11.5, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_btn = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_MEDIUM, 12.0, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_chrome_title = chrome::create_title_format(&dwrite)?;

        let ellipsis = unsafe {
            let e = dwrite.CreateEllipsisTrimmingSign(&fmt_title)?;
            fmt_title.SetTrimming(
                &DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                },
                &e,
            )?;
            let _ = fmt_title.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let _ = fmt_format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let _ = fmt_small.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let _ = fmt_card.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            e
        };

        let (desired_manager, needs_bg_manager_refresh) =
            match (cache.desired_id.as_deref(), cache.desired_name.as_deref(), cache.desired_exe_path.as_deref()) {
                (Some(cid), Some(cname), Some(cexe)) => {
                    let id_matches = settings
                        .desired_manager_id
                        .as_deref()
                        .map(|want| want == cid)
                        .unwrap_or(true);
                    if id_matches && !cexe.is_empty() && std::path::Path::new(cexe).exists() {
                        (
                            Some(ArchiveManager {
                                id: cid.to_string(),
                                name: cname.to_string(),
                                exe_path: cexe.to_string(),
                                is_ah: false,
                                is_custom: cid.starts_with("custom:"),
                                reg_app_name: None,
                                reg_app_is_user: false,
                                reg_caps_path: None,
                            }),
                            false,
                        )
                    } else {
                        (None, true)
                    }
                }
                _ => (None, true),
            };

        let paths = archive_helper_core::deduplicate_archive_paths(&paths);
        let total_archive_size: u64 = paths
            .iter()
            .map(|p| archive_helper_core::archive_total_size(p))
            .sum();

        let (header_label, format_badge) = if paths.len() == 1 {
            let p = &paths[0];
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Archive".to_string());
            let badge = detect_archive_format(p)
                .map(|f| f.display_name().to_string())
                .unwrap_or_else(|| "FILE".to_string());
            (name, badge)
        } else {
            (format!("{} archives selected", paths.len()), "BATCH".to_string())
        };

        let checkboxes = compute_qo_checkboxes(&dwrite, &fmt_chk);
        let (pw_save_full_rect, pw_save_box_rect) = compute_pw_save_rects(&dwrite, &fmt_chk);
        let (evt_tx, evt_rx) = mpsc::channel();

        let mut this = Self {
            hwnd,
            pw_edit_hwnd: None,
            pw_edit_font: None,
            edit_bg_brush,
            bg_brush,
            icon_small,
            icon_big,
            geom_check: build_svg_path_geometry(&d2d_factory, CHECKBOX_CHECK_SVG)?,
            geom_gear: build_svg_path_geometry(&d2d_factory, GEAR_SVG)?,
            geom_pause: build_svg_path_geometry(&d2d_factory, PAUSE_SVG)?,
            geom_play: build_svg_path_geometry(&d2d_factory, PLAY_SVG)?,
            geom_cancel: build_svg_path_geometry(&d2d_factory, CANCEL_SVG)?,
            d2d_factory,
            dwrite,
            rt: None,
            brush: None,
            icon_cache: D2dIconCache::new(),
            round_stroke,
            fmt_title,
            fmt_badge,
            fmt_format,
            fmt_card,
            fmt_card_sub,
            fmt_chk,
            fmt_small,
            fmt_btn,
            fmt_chrome_title,
            _ellipsis: ellipsis,
            paths,
            header_label,
            format_badge,
            total_archive_size,
            settings,
            desired_manager,
            needs_bg_manager_refresh,
            bg_icon_refresh_started: false,
            checkboxes,
            hover: QoHit::None,
            active: QoHit::None,
            tracking_mouse: false,
            chrome: ChromeState::new("Archive Helper", rounded_corners),
            extracting: false,
            paused: false,
            cancelling: false,
            cancelled: false,
            cancel_token: None,
            progress_ratio: 0.0,
            anim_ratio: 0.0,
            progress_label: String::new(),
            error_message: None,
            highlight_open_with: false,
            pw_modal_visible: false,
            pw_wrong: false,
            pw_save_checked: false,
            pw_save_full_rect,
            pw_save_box_rect,
            last_tick: Instant::now(),
            anim_timer_active: false,
            taskbar: TaskbarProgress::new(hwnd),
            evt_tx,
            evt_rx,
        };
        this.ensure_rt()?;
        Ok(this)
    }

    fn reload_managers(&mut self) {
        self.settings = AppSettings::load();
        let cache = QuickOpenCache::load();
        if let (Some(cid), Some(cname), Some(cexe)) = (
            cache.desired_id.as_deref(),
            cache.desired_name.as_deref(),
            cache.desired_exe_path.as_deref(),
        ) {
            let id_matches = self
                .settings
                .desired_manager_id
                .as_deref()
                .map(|want| want == cid)
                .unwrap_or(true);
            if id_matches && !cexe.is_empty() && std::path::Path::new(cexe).exists() {
                self.desired_manager = Some(ArchiveManager {
                    id: cid.to_string(),
                    name: cname.to_string(),
                    exe_path: cexe.to_string(),
                    is_ah: false,
                    is_custom: cid.starts_with("custom:"),
                    reg_app_name: None,
                    reg_app_is_user: false,
                    reg_caps_path: None,
                });
                self.needs_bg_manager_refresh = false;
                self.bg_icon_refresh_started = false;
                return;
            }
        }
        self.needs_bg_manager_refresh = true;
        self.bg_icon_refresh_started = false;
        self.maybe_spawn_bg_cache_refresh();
    }

    fn maybe_spawn_bg_cache_refresh(&mut self) {
        if self.needs_bg_manager_refresh {
            self.needs_bg_manager_refresh = false;
            let custom = self.settings.custom_managers.clone();
            let desired_id = self.settings.desired_manager_id.clone();
            let tx = self.evt_tx.clone();
            let hwnd_raw = self.hwnd.0 as isize;
            std::thread::spawn(move || {
                let managers = detect_installed_managers(&custom);
                let desired = resolve_desired_manager(&managers, desired_id.as_deref()).cloned();
                let mut cache = QuickOpenCache::load();
                cache.desired_id = desired.as_ref().map(|m| m.id.clone());
                cache.desired_name = desired.as_ref().map(|m| m.name.clone());
                cache.desired_exe_path = desired.as_ref().map(|m| m.exe_path.clone());
                cache.save();
                let icon_exe = desired.as_ref().map(|m| m.exe_path.clone());
                if let Some(ref exe) = icon_exe {
                    let _ = crate::icon_cache::load_exe_icon_raw(exe);
                }
                let _ = tx.send(QoEvent::CacheRefreshed {
                    desired,
                    icon_exe_refreshed: icon_exe,
                });
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut _)),
                        WM_QO_CACHE_READY,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            });
        }
    }

    fn spawn_bg_icon_refresh(&mut self, exe_path: String) {
        if self.bg_icon_refresh_started {
            return;
        }
        self.bg_icon_refresh_started = true;
        let tx = self.evt_tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            crate::icon_cache::invalidate_mem_exe_icon(&exe_path);
            let _ = crate::icon_cache::load_exe_icon_raw(&exe_path);
            let _ = tx.send(QoEvent::CacheRefreshed {
                desired: None,
                icon_exe_refreshed: Some(exe_path),
            });
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut _)),
                    WM_QO_CACHE_READY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn ensure_rt(&mut self) -> windows_core::Result<()> {
        if self.rt.is_some() {
            return Ok(());
        }
        unsafe {
            let mut rc = RECT::default();
            GetClientRect(self.hwnd, &mut rc)?;
            let dpi = GetDpiForWindow(self.hwnd);
            let dpi_f = if dpi > 0 { dpi as f32 } else { 96.0 };
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: windows::Win32::Graphics::Direct2D::Common::D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: dpi_f,
                dpiY: dpi_f,
                ..Default::default()
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U {
                    width: (rc.right - rc.left).max(1) as u32,
                    height: (rc.bottom - rc.top).max(1) as u32,
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let rt = self.d2d_factory.CreateHwndRenderTarget(&rt_props, &hwnd_props)?;
            let brush = rt.CreateSolidColorBrush(&rgb(0xFFFFFF), None)?;
            self.icon_cache.clear();
            self.rt = Some(rt);
            self.brush = Some(brush);
        }
        Ok(())
    }

    fn dpi_scale(&self) -> f32 {
        unsafe {
            let dpi = GetDpiForWindow(self.hwnd);
            if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 }
        }
    }

    fn dip(&self, lp: LPARAM) -> (f32, f32) {
        let s = self.dpi_scale();
        (
            (lp.0 & 0xFFFF) as i16 as f32 / s,
            ((lp.0 >> 16) & 0xFFFF) as i16 as f32 / s,
        )
    }

    fn chk_checked(&self, hit: QoHit) -> bool {
        match hit {
            QoHit::ChkDelete => self.settings.quick_delete_unzip,
            QoHit::ChkFast => self.settings.quick_fast_unzip,
            QoHit::ChkKeepTopDir => self.settings.quick_keep_top_dir,
            QoHit::ChkKeepMtime => self.settings.quick_keep_mtime_unzip,
            _ => false,
        }
    }

    fn toggle_chk(&mut self, hit: QoHit) {
        match hit {
            QoHit::ChkDelete => self.settings.quick_delete_unzip = !self.settings.quick_delete_unzip,
            QoHit::ChkFast => self.settings.quick_fast_unzip = !self.settings.quick_fast_unzip,
            QoHit::ChkKeepTopDir => self.settings.quick_keep_top_dir = !self.settings.quick_keep_top_dir,
            QoHit::ChkKeepMtime => self.settings.quick_keep_mtime_unzip = !self.settings.quick_keep_mtime_unzip,
            _ => return,
        }
        self.settings.save();
    }

    fn hit_test(&self, x: f32, y: f32) -> QoHit {
        if self.pw_modal_visible {
            let (_, _, cancel_r, submit_r) = pw_modal_rects();
            if pt_in_rect(&self.pw_save_full_rect, x, y) {
                return QoHit::PwSavePass;
            }
            if pt_in_rect(&cancel_r, x, y) {
                return QoHit::PwCancel;
            }
            if pt_in_rect(&submit_r, x, y) {
                return QoHit::PwSubmit;
            }
            return QoHit::None;
        }
        if !self.extracting && pt_in_rect(&BTN_UNZIP_RECT, x, y) {
            return QoHit::BtnUnzip;
        }
        if self.extracting && !self.cancelling {
            if pt_in_rect(&BTN_PAUSE_RECT, x, y) {
                return QoHit::BtnPause;
            }
            if pt_in_rect(&BTN_CANCEL_RECT, x, y) {
                return QoHit::BtnCancel;
            }
        }
        if pt_in_rect(&BTN_OPEN_WITH_RECT, x, y) {
            return QoHit::BtnOpenWith;
        }
        if pt_in_rect(&BTN_SETTINGS_RECT, x, y) {
            return QoHit::BtnSettings;
        }
        if !self.extracting {
            for chk in &self.checkboxes {
                if pt_in_rect(&chk.full_rect, x, y) {
                    return chk.hit;
                }
            }
        }
        QoHit::None
    }

    fn sync_anim(&mut self) {
        let need = (self.extracting && !self.paused) || (self.progress_ratio - self.anim_ratio).abs() > 0.002;
        unsafe {
            if need && !self.anim_timer_active {
                SetTimer(Some(self.hwnd), TIMER_QO_ANIM, 16, None);
                self.anim_timer_active = true;
            } else if !need && self.anim_timer_active {
                let _ = KillTimer(Some(self.hwnd), TIMER_QO_ANIM);
                self.anim_timer_active = false;
            }
        }
    }

    fn repaint(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn start_extract(&mut self, password: Option<String>, save_password_on_success: bool) {
        if self.extracting || self.paths.is_empty() {
            return;
        }
        self.extracting = true;
        self.paused = false;
        self.cancelling = false;
        self.cancelled = false;
        self.error_message = None;
        self.highlight_open_with = false;
        self.progress_ratio = 0.0;
        self.anim_ratio = 0.0;
        self.progress_label = "Scanning…".to_string();
        self.taskbar.set_state(TaskbarState::Indeterminate);

        let token = Arc::new(CancellationToken::new());
        self.cancel_token = Some(token.clone());

        let paths = self.paths.clone();
        let delete_original = self.settings.quick_delete_unzip;
        let fast = self.settings.quick_fast_unzip;
        let keep_top_dir = self.settings.quick_keep_top_dir;
        let keep_mtime = self.settings.quick_keep_mtime_unzip;
        let tx = self.evt_tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;

        let post = move |ev: QoEvent| {
            let _ = tx.send(ev);
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_QO_EVENT, WPARAM(0), LPARAM(0));
            }
        };

        std::thread::spawn(move || {
            let (_, per_job_threads) = recommended_batch_concurrency_for_op(
                fast,
                paths.len(),
                true,
                paths.first().map(|p| p.as_path()),
            );

            let mut grand_bytes = 0u64;
            let mut grand_files = 0usize;
            for p in &paths {
                let (b, f) = inspect_archive(p).unwrap_or((0, 1));
                grand_bytes = grand_bytes.saturating_add(b);
                grand_files = grand_files.saturating_add(f);
            }
            if grand_bytes == 0 {
                grand_bytes = paths
                    .iter()
                    .map(|p| archive_helper_core::archive_total_size(p))
                    .sum();
            }

            let is_manual_pw = password.is_some();
            let manual_pw = password.clone();
            let mut active_password = password;
            let mut saved_candidates: Option<Vec<String>> = None;
            let mut done_bytes = 0u64;
            let mut done_files = 0usize;
            let mut last_out_dir: Option<PathBuf> = None;

            for p in &paths {
                if token.check_cancelled().is_err() {
                    post(QoEvent::Cancelled);
                    return;
                }
                let run_attempt = |pw: Option<String>| {
                    let opts = UnzipOptions {
                        delete_original,
                        keep_top_dir,
                        destination_dir: None,
                        keep_mtime,
                        max_threads: Some(per_job_threads),
                        password: pw,
                    };
                    let coordinator = BatchCoordinator::new(1);
                    let task = BatchTask::Unzip {
                        id: "qo".to_string(),
                        archive_path: p.clone(),
                        options: opts,
                    };
                    let (prx, rrx) = coordinator.execute_batch(vec![task], Some((*token).clone()));
                    let post_prog = post.clone();
                    let base_b = done_bytes;
                    let base_f = done_files;
                    let forward = std::thread::spawn(move || {
                        while let Ok(upd) = prx.recv() {
                            post_prog(QoEvent::Progress {
                                bytes: base_b.saturating_add(upd.bytes_processed),
                                total_bytes: grand_bytes.max(base_b.saturating_add(upd.total_bytes)),
                                files: base_f.saturating_add(upd.files_processed),
                                total_files: grand_files.max(base_f.saturating_add(upd.total_files)),
                            });
                        }
                    });

                    let res = match rrx.recv() {
                        Ok((_, BatchTaskResult::Unzip(r))) => r,
                        _ => Err(ArchiveError::Cancelled),
                    };
                    let _ = forward.join();
                    res
                };

                let mut res = run_attempt(active_password.clone());
                if !is_manual_pw
                    && matches!(
                        res,
                        Err(ArchiveError::PasswordRequired | ArchiveError::WrongPassword)
                    )
                {
                    let candidates = saved_candidates.get_or_insert_with(crate::passwords::load);
                    for candidate in candidates.iter() {
                        if active_password.as_deref() == Some(candidate.as_str()) {
                            continue;
                        }
                        if token.check_cancelled().is_err() {
                            post(QoEvent::Cancelled);
                            return;
                        }
                        match run_attempt(Some(candidate.clone())) {
                            Ok(ok) => {
                                crate::passwords::promote_if_present(candidate);
                                active_password = Some(candidate.clone());
                                res = Ok(ok);
                                break;
                            }
                            Err(ArchiveError::PasswordRequired | ArchiveError::WrongPassword) => {
                                continue;
                            }
                            Err(e) => {
                                res = Err(e);
                                break;
                            }
                        }
                    }
                }

                match res {
                    Ok(ok) => {
                        done_bytes = done_bytes.saturating_add(ok.bytes_extracted);
                        done_files = done_files.saturating_add(ok.files_extracted);
                        last_out_dir = Some(ok.output_dir);
                    }
                    Err(ArchiveError::PasswordRequired) => {
                        post(QoEvent::PasswordNeeded { wrong_password: false });
                        return;
                    }
                    Err(ArchiveError::WrongPassword) => {
                        post(QoEvent::PasswordNeeded {
                            wrong_password: is_manual_pw,
                        });
                        return;
                    }
                    Err(ArchiveError::Cancelled) => {
                        post(QoEvent::Cancelled);
                        return;
                    }
                    Err(e) => {
                        crate::error_log::append_entry(
                            "quick_open",
                            &format!("{}: {e}", p.display()),
                        );
                        post(QoEvent::Error(e.to_string()));
                        return;
                    }
                }
            }

            if save_password_on_success {
                if let Some(ref pw) = manual_pw {
                    crate::passwords::save_password(pw);
                }
            }

            let open_folder = if paths.len() == 1 && keep_top_dir {
                last_out_dir
                    .or_else(|| paths[0].parent().map(|p| p.to_path_buf()))
                    .unwrap_or_else(|| PathBuf::from("."))
            } else {
                paths[0]
                    .parent()
                    .map(|p| p.to_path_buf())
                    .or(last_out_dir)
                    .unwrap_or_else(|| PathBuf::from("."))
            };
            post(QoEvent::Done { open_folder });
        });

        self.sync_anim();
        self.repaint();
    }

    fn active_taskbar_state(&self, total_bytes: u64, files: usize, total_files: usize) -> TaskbarState {
        if self.paused {
            let val = match ratio_to_permille(self.progress_ratio) {
                0 => PROGRESS_TOTAL,
                v => v,
            };
            TaskbarState::Paused(val)
        } else if total_bytes > 0 {
            TaskbarState::from_ratio(self.progress_ratio)
        } else if total_files > 0 {
            TaskbarState::from_ratio(files as f32 / total_files as f32)
        } else {
            TaskbarState::Indeterminate
        }
    }

    fn drain_events(&mut self) -> QoAction {
        let mut action = QoAction::None;
        while let Ok(ev) = self.evt_rx.try_recv() {
            match ev {
                QoEvent::Progress {
                    bytes,
                    total_bytes,
                    files,
                    total_files,
                } => {
                    let denom = total_bytes.max(1) as f32;
                    self.progress_ratio = (bytes as f32 / denom).clamp(0.0, 1.0);
                    let pct = (self.progress_ratio * 100.0).round() as u32;
                    self.progress_label = if total_files > 1 {
                        format!("{pct}%  ({files}/{total_files})")
                    } else {
                        format!("{pct}%")
                    };
                    if self.extracting {
                        self.taskbar
                            .set_state(self.active_taskbar_state(total_bytes, files, total_files));
                    }
                }
                QoEvent::Done { open_folder } => {
                    self.extracting = false;
                    self.paused = false;
                    self.cancelling = false;
                    self.cancel_token = None;
                    self.progress_ratio = 1.0;
                    self.anim_ratio = 1.0;
                    self.taskbar.set_state(TaskbarState::Normal(PROGRESS_TOTAL));
                    action = QoAction::OpenFolderAndClose(open_folder);
                    break;
                }
                QoEvent::PasswordNeeded { wrong_password } => {
                    self.extracting = false;
                    self.paused = false;
                    self.cancelling = false;
                    self.cancel_token = None;
                    self.progress_ratio = 0.0;
                    self.anim_ratio = 0.0;
                    self.progress_label.clear();
                    self.taskbar.set_state(TaskbarState::Paused(PROGRESS_TOTAL));
                    self.pw_modal_visible = true;
                    self.pw_wrong = wrong_password;
                    action = QoAction::OpenPwEdit;
                }
                QoEvent::Cancelled => {
                    self.extracting = false;
                    self.paused = false;
                    self.cancelling = false;
                    self.cancelled = true;
                    self.cancel_token = None;
                    self.progress_ratio = 0.0;
                    self.anim_ratio = 0.0;
                    self.progress_label.clear();
                    self.error_message = None;
                    self.highlight_open_with = false;
                    self.taskbar.clear();
                }
                QoEvent::Error(msg) => {
                    let err_val = match ratio_to_permille(self.progress_ratio) {
                        0 => PROGRESS_TOTAL,
                        v => v,
                    };
                    self.extracting = false;
                    self.paused = false;
                    self.cancelling = false;
                    self.cancel_token = None;
                    self.progress_ratio = 0.0;
                    self.anim_ratio = 0.0;
                    self.progress_label.clear();
                    self.taskbar.set_state(TaskbarState::Error(err_val));
                    self.error_message = Some(msg);
                    self.highlight_open_with = true;
                }
                QoEvent::CacheRefreshed {
                    desired,
                    icon_exe_refreshed,
                } => {
                    if let Some(m) = desired {
                        self.desired_manager = Some(m);
                    }
                    if let Some(ref exe) = icon_exe_refreshed {
                        self.icon_cache.invalidate_exe(exe);
                        self.bg_icon_refresh_started = false;
                    }
                }
            }
        }
        if !matches!(action, QoAction::OpenFolderAndClose(_)) {
            self.sync_anim();
            self.repaint();
        }
        action
    }

    fn read_pw(&self) -> String {
        let Some(edit) = self.pw_edit_hwnd else { return String::new() };
        unsafe {
            let len = GetWindowTextLengthW(edit);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let copied = GetWindowTextW(edit, &mut buf);
            String::from_utf16_lossy(&buf[..copied as usize])
        }
    }

    fn submit_pw(&mut self) -> QoAction {
        let pw = self.read_pw();
        if pw.is_empty() {
            self.pw_wrong = true;
            self.repaint();
            return QoAction::None;
        }
        self.pw_modal_visible = false;
        let save = self.pw_save_checked;
        self.start_extract(Some(pw), save);
        QoAction::ClosePwEdit
    }

    fn cancel_pw(&mut self) -> QoAction {
        self.pw_modal_visible = false;
        self.pw_wrong = false;
        self.pw_save_checked = false;
        self.taskbar.clear();
        self.repaint();
        QoAction::ClosePwEdit
    }

    fn handle_click(&mut self, hit: QoHit) -> QoAction {
        match hit {
            QoHit::BtnUnzip => self.start_extract(None, false),
            QoHit::BtnPause => {
                if self.extracting && !self.cancelling {
                    if let Some(token) = &self.cancel_token {
                        self.paused = token.toggle_pause();
                        let val = match ratio_to_permille(self.progress_ratio) {
                            0 => PROGRESS_TOTAL,
                            v => v,
                        };
                        let next_tb = if self.paused {
                            TaskbarState::Paused(val)
                        } else if self.progress_ratio > 0.0 {
                            TaskbarState::Normal(ratio_to_permille(self.progress_ratio))
                        } else {
                            TaskbarState::Indeterminate
                        };
                        self.taskbar.set_state(next_tb);
                        self.sync_anim();
                    }
                }
            }
            QoHit::BtnCancel => {
                if self.extracting && !self.cancelling {
                    if let Some(token) = &self.cancel_token {
                        token.cancel();
                    }
                    self.paused = false;
                    self.cancelling = true;
                    self.sync_anim();
                }
            }
            QoHit::BtnOpenWith => {
                if let Some(ref mgr) = self.desired_manager {
                    match launch_with_manager(&mgr.exe_path, &self.paths) {
                        Ok(()) => {
                            if let Some(token) = &self.cancel_token {
                                token.cancel();
                            }
                            return QoAction::Close;
                        }
                        Err(e) => {
                            crate::error_log::append_entry(
                                "quick_open",
                                &format!("Failed to launch {}: {e}", mgr.exe_path),
                            );
                            self.error_message = Some(e);
                        }
                    }
                } else {
                    return QoAction::OpenSettings;
                }
            }
            QoHit::ChkDelete | QoHit::ChkFast | QoHit::ChkKeepTopDir | QoHit::ChkKeepMtime => {
                self.toggle_chk(hit);
            }
            QoHit::BtnSettings => {
                return QoAction::OpenSettings;
            }
            QoHit::PwCancel => return self.cancel_pw(),
            QoHit::PwSubmit => return self.submit_pw(),
            QoHit::PwSavePass => {
                self.pw_save_checked = !self.pw_save_checked;
                self.repaint();
                return QoAction::FocusPwEdit;
            }
            QoHit::None => {}
        }
        self.repaint();
        QoAction::None
    }

    fn paint(&mut self) {
        if self.ensure_rt().is_err() {
            return;
        }
        let Some(rt) = self.rt.clone() else { return };
        let Some(brush) = self.brush.clone() else { return };

        let ah_bmp = self.icon_cache.get_or_create_ah(&rt, ICON_ICO);
        let (mgr_bmp, mgr_icon_stale) = match self.desired_manager.as_ref() {
            Some(m) => self.icon_cache.get_cached_exe_only(&rt, &m.exe_path),
            None => (None, false),
        };
        if mgr_icon_stale {
            if let Some(exe) = self.desired_manager.as_ref().map(|m| m.exe_path.clone()) {
                self.spawn_bg_icon_refresh(exe);
            }
        }

        unsafe {
            rt.BeginDraw();
            rt.SetTransform(&identity());
            rt.Clear(Some(&rgb(0x161616)));
            rt.SetTransform(&chrome::client_transform());

            // Header filename + format label
            draw_text(&rt, &brush, &self.fmt_title, &self.header_label, rect(16.0, 14.0, 294.0, 42.0), rgb(0xEEEEEE));
            let fmt_lower = self.format_badge.to_ascii_lowercase();
            draw_text(&rt, &brush, &self.fmt_format, &fmt_lower, rect(298.0, 14.0, 360.0, 42.0), rgb(0x7CB8FF));

            // Left card: unzip
            let unzip_cx = (BTN_UNZIP_RECT.left + BTN_UNZIP_RECT.right) * 0.5;
            let unzip_hov = !self.extracting && self.hover == QoHit::BtnUnzip;
            let unzip_bg = if self.extracting && self.paused {
                rgb(0x2B2214)
            } else if self.extracting {
                rgb(0x18251C)
            } else if self.active == QoHit::BtnUnzip {
                rgb(0x1C1C1C)
            } else if unzip_hov {
                rgb(0x282828)
            } else {
                rgb(0x202020)
            };
            let unzip_border = if self.extracting && self.paused {
                rgb(0xE5A94C)
            } else if self.extracting {
                rgb(0x28A745)
            } else if unzip_hov {
                rgb(0x28A745)
            } else {
                rgb(0x383838)
            };
            draw_box(&rt, &brush, BTN_UNZIP_RECT, 10.0, unzip_bg, unzip_border, if self.extracting || unzip_hov { 1.8 } else { 1.5 });
            if !self.extracting {
                let key_r = rect(BTN_UNZIP_RECT.right - 26.0, BTN_UNZIP_RECT.top + 8.0, BTN_UNZIP_RECT.right - 8.0, BTN_UNZIP_RECT.top + 26.0);
                let (k_bg, k_bd, k_fg) = if unzip_hov {
                    (rgb(0x333333), rgb(0x28A745), rgb(0xFFFFFF))
                } else {
                    (rgb(0x262626), rgb(0x3E3E3E), rgb(0xCCCCCC))
                };
                draw_box(&rt, &brush, key_r, 4.0, k_bg, k_bd, 1.0);
                draw_text(&rt, &brush, &self.fmt_badge, "A", key_r, k_fg);
            }
            if let Some(ref b) = ah_bmp {
                draw_bitmap_in_rect(&rt, b, rect(unzip_cx - 22.0, 62.0, unzip_cx + 22.0, 106.0), 1.0);
            }
            if self.extracting {
                let bar_bg = rect(BTN_UNZIP_RECT.left + 16.0, 118.0, BTN_UNZIP_RECT.right - 16.0, 126.0);
                draw_box(&rt, &brush, bar_bg, 4.0, rgb(0x2B2B2B), rgb(0x2B2B2B), 0.0);
                let fill_w = (bar_bg.right - bar_bg.left) * self.anim_ratio.clamp(0.0, 1.0);
                if fill_w > 1.0 {
                    let bar_col = if self.paused {
                        rgb(0xE5A94C)
                    } else {
                        rgb(0x28A745)
                    };
                    draw_box(&rt, &brush, rect(bar_bg.left, bar_bg.top, bar_bg.left + fill_w, bar_bg.bottom), 4.0, bar_col, bar_col, 0.0);
                }
            } else {
                let size_str = format_bytes(self.total_archive_size, self.settings.use_binary_units);
                let unzip_w = measure_text_w(&self.dwrite, &self.fmt_card, "unzip");
                let size_w = measure_text_w(&self.dwrite, &self.fmt_card_sub, &size_str);
                let gap = 6.0;
                let pair_w = unzip_w + gap + size_w;
                let start_x = (unzip_cx - pair_w * 0.5).max(BTN_UNZIP_RECT.left + 8.0);
                draw_text(&rt, &brush, &self.fmt_card, "unzip", rect(start_x - 2.0, 111.0, start_x + unzip_w + 2.0, 136.0), rgb(0xEEEEEE));
                draw_text(&rt, &brush, &self.fmt_card_sub, &size_str, rect(start_x + unzip_w + gap - 2.0, 112.0, start_x + pair_w + 4.0, 136.0), rgb(0x888888));
            }

            // Right card: <desired manager>
            let open_cx = (BTN_OPEN_WITH_RECT.left + BTN_OPEN_WITH_RECT.right) * 0.5;
            let open_hov = self.hover == QoHit::BtnOpenWith;
            let open_bg = if self.active == QoHit::BtnOpenWith {
                rgb(0x1C1C1C)
            } else if open_hov {
                rgb(0x282828)
            } else {
                rgb(0x202020)
            };
            let open_border = if self.highlight_open_with {
                rgb(0xE5A94C)
            } else if open_hov {
                rgb(0x007ACC)
            } else {
                rgb(0x383838)
            };
            draw_box(&rt, &brush, BTN_OPEN_WITH_RECT, 10.0, open_bg, open_border, if self.highlight_open_with || open_hov { 1.8 } else { 1.5 });
            {
                let key_r = rect(BTN_OPEN_WITH_RECT.left + 8.0, BTN_OPEN_WITH_RECT.top + 8.0, BTN_OPEN_WITH_RECT.left + 26.0, BTN_OPEN_WITH_RECT.top + 26.0);
                let (k_bg, k_bd, k_fg) = if self.highlight_open_with {
                    (rgb(0x2B2214), rgb(0xE5A94C), rgb(0xF5C878))
                } else if open_hov {
                    (rgb(0x333333), rgb(0x007ACC), rgb(0xFFFFFF))
                } else {
                    (rgb(0x262626), rgb(0x3E3E3E), rgb(0xCCCCCC))
                };
                draw_box(&rt, &brush, key_r, 4.0, k_bg, k_bd, 1.0);
                draw_text(&rt, &brush, &self.fmt_badge, "D", key_r, k_fg);
            }
            if let Some(ref b) = mgr_bmp {
                draw_bitmap_in_rect(&rt, b, rect(open_cx - 22.0, 62.0, open_cx + 22.0, 106.0), 1.0);
            }
            let open_title = match &self.desired_manager {
                Some(m) => m.name.as_str(),
                None => "choose app…",
            };
            draw_text(
                &rt,
                &brush,
                &self.fmt_card,
                open_title,
                rect(BTN_OPEN_WITH_RECT.left + 8.0, 111.0, BTN_OPEN_WITH_RECT.right - 8.0, 136.0),
                if self.highlight_open_with { rgb(0xE5A94C) } else { rgb(0xEEEEEE) },
            );

            // Checkboxes (Quick-Open specific)
            for chk in &self.checkboxes {
                let checked = self.chk_checked(chk.hit);
                let hov = !self.extracting && self.hover == chk.hit;
                let (fill, border) = match (checked, hov) {
                    (true, true) => (rgb(0x1A8AD4), rgb(0x1A8AD4)),
                    (true, false) => (rgb(0x007ACC), rgb(0x007ACC)),
                    (false, true) => (rgb(0x2E2E2E), rgb(0x007ACC)),
                    (false, false) => (rgb(0x242424), rgb(0x4A4A4A)),
                };
                draw_box(&rt, &brush, chk.box_rect, 3.0, fill, border, 1.4);
                if checked {
                    self.draw_svg_stroke(
                        &rt,
                        &brush,
                        &self.geom_check,
                        (0.0, 0.0, 16.0, 16.0),
                        rect(chk.box_rect.left + 2.0, chk.box_rect.top + 2.0, chk.box_rect.right - 2.0, chk.box_rect.bottom - 2.0),
                        rgb(0xFFFFFF),
                        2.0,
                    );
                }
                draw_text(
                    &rt,
                    &brush,
                    &self.fmt_chk,
                    chk.label,
                    rect(chk.text_x, chk.full_rect.top, chk.full_rect.right + 4.0, chk.full_rect.bottom),
                    if self.extracting { rgb(0x777777) } else { rgb(0xCCCCCC) },
                );
            }

            // Bottom status / error + Pause/Cancel + Settings button
            let status_max_x = if self.extracting { 210.0 } else { 270.0 };
            if let Some(ref err) = self.error_message {
                draw_text(&rt, &brush, &self.fmt_small, err, rect(16.0, 188.0, status_max_x, 214.0), rgb(0xFF6B6B));
            } else if self.cancelled {
                draw_text(&rt, &brush, &self.fmt_small, "Cancelled", rect(16.0, 188.0, status_max_x, 214.0), rgb(0xE5A94C));
            } else if self.extracting && self.cancelling {
                draw_text(&rt, &brush, &self.fmt_small, "Cancelling…", rect(16.0, 188.0, status_max_x, 214.0), rgb(0xE5A94C));
            } else if self.extracting && self.paused {
                let lbl = if self.progress_label.is_empty() {
                    "Paused".to_string()
                } else {
                    format!("Paused · {}", self.progress_label)
                };
                draw_text(&rt, &brush, &self.fmt_small, &lbl, rect(16.0, 188.0, status_max_x, 214.0), rgb(0xE5A94C));
            } else if !self.progress_label.is_empty() {
                draw_text(&rt, &brush, &self.fmt_small, &self.progress_label, rect(16.0, 188.0, status_max_x, 214.0), rgb(0x6EE792));
            }

            if self.extracting {
                let interactive = !self.cancelling;
                let p_hov = interactive && self.hover == QoHit::BtnPause;
                let p_prs = interactive && self.active == QoHit::BtnPause;
                if self.paused {
                    let (bg, bd, fg) = if !interactive {
                        (rgb(0x202020), rgb(0x363636), rgba(0x888888, 0.5))
                    } else if p_prs {
                        (rgb(0x231C11), rgb(0xF5C878), rgb(0xF5C878))
                    } else if p_hov {
                        (rgb(0x3B2F1B), rgb(0xF5C878), rgb(0xFFD98A))
                    } else {
                        (rgb(0x2B2214), rgb(0xE5A94C), rgb(0xE5A94C))
                    };
                    draw_box(&rt, &brush, BTN_PAUSE_RECT, 6.0, bg, bd, 1.0);
                    self.draw_svg_fill(
                        &rt,
                        &brush,
                        &self.geom_play,
                        (0.0, 0.0, 24.0, 24.0),
                        rect(BTN_PAUSE_RECT.left + 8.0, BTN_PAUSE_RECT.top + 7.0, BTN_PAUSE_RECT.right - 6.0, BTN_PAUSE_RECT.bottom - 7.0),
                        fg,
                    );
                } else {
                    let (bg, bd, fg) = if !interactive {
                        (rgb(0x202020), rgb(0x363636), rgba(0x888888, 0.5))
                    } else if p_prs {
                        (rgb(0x1E1E1E), rgb(0x007ACC), rgb(0xFFFFFF))
                    } else if p_hov {
                        (rgb(0x303030), rgb(0x555555), rgb(0xFFFFFF))
                    } else {
                        (rgb(0x222222), rgb(0x3A3A3A), rgb(0xCCCCCC))
                    };
                    draw_box(&rt, &brush, BTN_PAUSE_RECT, 6.0, bg, bd, 1.0);
                    self.draw_svg_stroke(
                        &rt,
                        &brush,
                        &self.geom_pause,
                        (0.0, 0.0, 24.0, 24.0),
                        rect(BTN_PAUSE_RECT.left + 6.5, BTN_PAUSE_RECT.top + 6.5, BTN_PAUSE_RECT.right - 6.5, BTN_PAUSE_RECT.bottom - 6.5),
                        fg,
                        2.5,
                    );
                }

                let c_hov = interactive && self.hover == QoHit::BtnCancel;
                let c_prs = interactive && self.active == QoHit::BtnCancel;
                let (c_bg, c_bd, c_fg) = if !interactive {
                    (rgb(0x202020), rgb(0x363636), rgba(0x888888, 0.5))
                } else if c_prs {
                    (rgb(0x2A1A1A), rgb(0xFF6B6B), rgb(0xFF8A8A))
                } else if c_hov {
                    (rgb(0x3A2020), rgb(0xFF6B6B), rgb(0xFF8A8A))
                } else {
                    (rgb(0x222222), rgb(0x3A3A3A), rgb(0xCCCCCC))
                };
                draw_box(&rt, &brush, BTN_CANCEL_RECT, 6.0, c_bg, c_bd, 1.0);
                self.draw_svg_stroke(
                    &rt,
                    &brush,
                    &self.geom_cancel,
                    (0.0, 0.0, 24.0, 24.0),
                    rect(BTN_CANCEL_RECT.left + 6.5, BTN_CANCEL_RECT.top + 6.5, BTN_CANCEL_RECT.right - 6.5, BTN_CANCEL_RECT.bottom - 6.5),
                    c_fg,
                    2.3,
                );
            }

            let set_hov = self.hover == QoHit::BtnSettings;
            draw_box(
                &rt,
                &brush,
                BTN_SETTINGS_RECT,
                6.0,
                if set_hov { rgb(0x303030) } else { rgb(0x222222) },
                if set_hov { rgb(0x555555) } else { rgb(0x3A3A3A) },
                1.0,
            );
            self.draw_svg_stroke(
                &rt,
                &brush,
                &self.geom_gear,
                (0.0, 0.0, 24.0, 24.0),
                rect(BTN_SETTINGS_RECT.left + 8.0, BTN_SETTINGS_RECT.top + 6.0, BTN_SETTINGS_RECT.left + 22.0, BTN_SETTINGS_RECT.top + 20.0),
                if set_hov { rgb(0xFFFFFF) } else { rgb(0xCCCCCC) },
                1.9,
            );
            draw_text(
                &rt,
                &brush,
                &self.fmt_btn,
                "Settings",
                rect(BTN_SETTINGS_RECT.left + 22.0, BTN_SETTINGS_RECT.top, BTN_SETTINGS_RECT.right - 4.0, BTN_SETTINGS_RECT.bottom),
                if set_hov { rgb(0xFFFFFF) } else { rgb(0xDDDDDD) },
            );

            // Password modal
            if self.pw_modal_visible {
                brush.SetColor(&rgba(0x000000, 0.68));
                rt.FillRectangle(&rect(0.0, 0.0, QO_WIDTH, QO_HEIGHT), &brush);
                let (box_r, input_r, cancel_r, submit_r) = pw_modal_rects();
                draw_box(&rt, &brush, box_r, 8.0, rgb(0x1A1A1A), rgb(0x3C3C3C), 1.5);
                let title = if self.pw_wrong { "Incorrect password — try again" } else { "Password required" };
                let title_col = if self.pw_wrong { rgb(0xFF6B6B) } else { rgb(0xEEEEEE) };
                draw_text(&rt, &brush, &self.fmt_title, title, rect(box_r.left + 16.0, box_r.top + 12.0, box_r.right - 16.0, box_r.top + 36.0), title_col);
                draw_text(&rt, &brush, &self.fmt_small, &self.header_label, rect(box_r.left + 16.0, box_r.top + 34.0, box_r.right - 16.0, box_r.top + 52.0), rgb(0x8E8E8E));
                draw_box(&rt, &brush, input_r, 4.0, rgb(0x242424), if self.pw_wrong { rgb(0xFF6B6B) } else { rgb(0x007ACC) }, 1.2);

                let save_hov = self.hover == QoHit::PwSavePass;
                let (s_fill, s_border) = match (self.pw_save_checked, save_hov) {
                    (true, true) => (rgb(0x1A8AD4), rgb(0x1A8AD4)),
                    (true, false) => (rgb(0x007ACC), rgb(0x007ACC)),
                    (false, true) => (rgb(0x2E2E2E), rgb(0x007ACC)),
                    (false, false) => (rgb(0x242424), rgb(0x4A4A4A)),
                };
                draw_box(&rt, &brush, self.pw_save_box_rect, 3.0, s_fill, s_border, 1.4);
                if self.pw_save_checked {
                    self.draw_svg_stroke(
                        &rt,
                        &brush,
                        &self.geom_check,
                        (0.0, 0.0, 16.0, 16.0),
                        rect(
                            self.pw_save_box_rect.left + 2.0,
                            self.pw_save_box_rect.top + 2.0,
                            self.pw_save_box_rect.right - 2.0,
                            self.pw_save_box_rect.bottom - 2.0,
                        ),
                        rgb(0xFFFFFF),
                        2.0,
                    );
                }
                draw_text(
                    &rt,
                    &brush,
                    &self.fmt_chk,
                    "save pass",
                    rect(
                        self.pw_save_box_rect.right + 5.0,
                        self.pw_save_full_rect.top,
                        self.pw_save_full_rect.right + 4.0,
                        self.pw_save_full_rect.bottom,
                    ),
                    rgb(0xCCCCCC),
                );

                draw_box(&rt, &brush, cancel_r, 5.0, if self.hover == QoHit::PwCancel { rgb(0x333333) } else { rgb(0x262626) }, rgb(0x444444), 1.0);
                draw_text(&rt, &brush, &self.fmt_btn, "Cancel", cancel_r, rgb(0xCCCCCC));

                draw_box(&rt, &brush, submit_r, 5.0, if self.hover == QoHit::PwSubmit { rgb(0x1A8AD4) } else { rgb(0x007ACC) }, rgb(0x007ACC), 1.0);
                draw_text(&rt, &brush, &self.fmt_btn, "Unlock & unzip", submit_r, rgb(0xFFFFFF));
            }

            rt.SetTransform(&identity());
            chrome::draw_chrome(
                &rt,
                &brush,
                &self.fmt_chrome_title,
                ah_bmp.as_ref(),
                QO_WIDTH,
                QO_HEIGHT + chrome::TITLEBAR_HEIGHT,
                &self.chrome,
            );

            if rt.EndDraw(None, None).is_err() {
                self.rt = None;
                self.brush = None;
                self.icon_cache.clear();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_svg_stroke(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        geom: &ID2D1PathGeometry,
        vb: (f32, f32, f32, f32),
        target: D2D_RECT_F,
        color: D2D1_COLOR_F,
        stroke_w: f32,
    ) {
        let tw = target.right - target.left;
        let th = target.bottom - target.top;
        let scale = (tw / (vb.2 - vb.0)).min(th / (vb.3 - vb.1));
        let tx = target.left + (tw - (vb.2 - vb.0) * scale) * 0.5 - vb.0 * scale;
        let ty = target.top + (th - (vb.3 - vb.1) * scale) * 0.5 - vb.1 * scale + chrome::TITLEBAR_HEIGHT;
        rt.SetTransform(&Matrix3x2 { M11: scale, M12: 0.0, M21: 0.0, M22: scale, M31: tx, M32: ty });
        brush.SetColor(&color);
        rt.DrawGeometry(geom, brush, stroke_w, Some(&self.round_stroke));
        rt.SetTransform(&chrome::client_transform());
    }

    unsafe fn draw_svg_fill(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        geom: &ID2D1PathGeometry,
        vb: (f32, f32, f32, f32),
        target: D2D_RECT_F,
        color: D2D1_COLOR_F,
    ) {
        let tw = target.right - target.left;
        let th = target.bottom - target.top;
        let scale = (tw / (vb.2 - vb.0)).min(th / (vb.3 - vb.1));
        let tx = target.left + (tw - (vb.2 - vb.0) * scale) * 0.5 - vb.0 * scale;
        let ty = target.top + (th - (vb.3 - vb.1) * scale) * 0.5 - vb.1 * scale + chrome::TITLEBAR_HEIGHT;
        rt.SetTransform(&Matrix3x2 { M11: scale, M12: 0.0, M21: 0.0, M22: scale, M31: tx, M32: ty });
        brush.SetColor(&color);
        rt.FillGeometry(geom, brush, None);
        rt.SetTransform(&chrome::client_transform());
    }
}

fn measure_text_w(dwrite: &IDWriteFactory, fmt: &IDWriteTextFormat, text: &str) -> f32 {
    let wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        dwrite
            .CreateTextLayout(&wide, fmt, 400.0, 40.0)
            .ok()
            .and_then(|l| {
                let mut m = Default::default();
                l.GetMetrics(&mut m).ok().map(|_| m.widthIncludingTrailingWhitespace)
            })
            .unwrap_or(40.0)
    }
}

fn compute_pw_save_rects(dwrite: &IDWriteFactory, fmt: &IDWriteTextFormat) -> (D2D_RECT_F, D2D_RECT_F) {
    let (box_r, _, cancel_r, submit_r) = pw_modal_rects();
    let x = box_r.left + 16.0;
    let cy = (submit_r.top + submit_r.bottom) * 0.5;
    let tw = measure_text_w(dwrite, fmt, "save pass");
    let max_right = (cancel_r.left - 8.0).max(x + 20.0);
    let full_r = rect(x, cy - 8.0, (x + 15.0 + 5.0 + tw).min(max_right), cy + 8.0);
    let chk_r = rect(x, cy - 7.5, x + 15.0, cy + 7.5);
    (full_r, chk_r)
}

fn compute_qo_checkboxes(dwrite: &IDWriteFactory, fmt: &IDWriteTextFormat) -> Vec<QoCheckbox> {
    let specs = [
        ("delete original", QoHit::ChkDelete),
        ("fast", QoHit::ChkFast),
        ("keep top dir", QoHit::ChkKeepTopDir),
        ("keep mtime", QoHit::ChkKeepMtime),
    ];
    let gap = 10.0;
    let mut widths = Vec::with_capacity(specs.len());
    let mut total_w = 0.0f32;
    for (i, (label, _)) in specs.iter().enumerate() {
        let tw = measure_text_w(dwrite, fmt, label);
        let iw = 15.0 + 5.0 + tw;
        widths.push(iw);
        total_w += iw;
        if i + 1 < specs.len() {
            total_w += gap;
        }
    }
    let mut x = ((QO_WIDTH - total_w) * 0.5).round();
    let y = 160.0;
    let mut out = Vec::with_capacity(specs.len());
    for ((label, hit), iw) in specs.into_iter().zip(widths) {
        out.push(QoCheckbox {
            hit,
            label,
            full_rect: rect(x, y, x + iw, y + 16.0),
            box_rect: rect(x, y + 0.5, x + 15.0, y + 15.5),
            text_x: x + 20.0,
        });
        x += iw + gap;
    }
    out
}

unsafe extern "system" fn pw_edit_subclass(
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
                let _ = PostMessageW(Some(parent), WM_QO_PW_SUBMIT, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            }
            if wparam.0 == VK_ESCAPE.0 as usize {
                let _ = PostMessageW(Some(parent), WM_QO_PW_CANCEL, WPARAM(0), LPARAM(0));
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

unsafe extern "system" fn qo_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(res) = chrome::handle_pre_init_nc_message(hwnd, msg, wparam, lparam) {
        if msg == WM_NCACTIVATE {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<QuickOpenController>;
            if !ptr.is_null() {
                if let Ok(mut ctrl) = (*ptr).try_borrow_mut() {
                    ctrl.chrome.is_active = wparam.0 != 0;
                    ctrl.repaint();
                }
            }
        }
        return res;
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<QuickOpenController>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let cell = &*ptr;

    match msg {
        WM_NCHITTEST => {
            if let Some(res) = chrome::handle_nchittest(hwnd, lparam, QO_WIDTH) {
                return res;
            }
        }
        WM_NCMOUSEMOVE => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                if ctrl.chrome.handle_nc_mouse_move() {
                    ctrl.repaint();
                }
            }
        }
        WM_CAPTURECHANGED => {
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                if ctrl.chrome.handle_capture_changed() {
                    ctrl.repaint();
                }
            }
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            cell.borrow_mut().paint();
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        WM_SIZE => {
            if let Some(rt) = &cell.borrow().rt {
                let mut rc = RECT::default();
                if GetClientRect(hwnd, &mut rc).is_ok() {
                    let _ = rt.Resize(&D2D_SIZE_U {
                        width: (rc.right - rc.left).max(1) as u32,
                        height: (rc.bottom - rc.top).max(1) as u32,
                    });
                }
            }
            return LRESULT(0);
        }
        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) != 0;
            let mut ctrl = cell.borrow_mut();
            ctrl.chrome.is_active = active;
            if active {
                ctrl.reload_managers();
            }
            ctrl.repaint();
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
            if (lparam.0 & 0xFFFF) as u16 == 1 {
                let ctrl = cell.borrow();
                let cur = if ctrl.chrome.hover != ChromeHit::None {
                    IDC_ARROW
                } else if ctrl.hover != QoHit::None {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                if let Ok(c) = LoadCursorW(None, cur) {
                    SetCursor(Some(c));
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
            let (raw_x, raw_y) = ctrl.dip(lparam);
            let (consumed, chrome_changed) =
                ctrl.chrome.handle_mouse_move(hwnd, raw_x, raw_y, QO_WIDTH);
            if consumed || raw_y < chrome::TITLEBAR_HEIGHT {
                let inner_changed = ctrl.hover != QoHit::None;
                ctrl.hover = QoHit::None;
                if chrome_changed || inner_changed {
                    ctrl.repaint();
                }
                return LRESULT(0);
            }
            let next = ctrl.hit_test(raw_x, raw_y - chrome::TITLEBAR_HEIGHT);
            if chrome_changed || ctrl.hover != next {
                ctrl.hover = next;
                ctrl.repaint();
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            let mut ctrl = cell.borrow_mut();
            ctrl.tracking_mouse = false;
            let mut repaint = ctrl.chrome.handle_mouse_leave();
            if ctrl.hover != QoHit::None {
                ctrl.hover = QoHit::None;
                repaint = true;
            }
            if repaint {
                ctrl.repaint();
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let mut ctrl = cell.borrow_mut();
            let (raw_x, raw_y) = ctrl.dip(lparam);
            if ctrl.chrome.handle_lbutton_down(hwnd, raw_x, raw_y, QO_WIDTH)
                || raw_y < chrome::TITLEBAR_HEIGHT
            {
                return LRESULT(0);
            }
            ctrl.active = ctrl.hit_test(raw_x, raw_y - chrome::TITLEBAR_HEIGHT);
            SetCapture(hwnd);
            ctrl.repaint();
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let chrome_action = {
                let mut ctrl = cell.borrow_mut();
                let (raw_x, raw_y) = ctrl.dip(lparam);
                let (consumed, action) =
                    ctrl.chrome.handle_lbutton_up(hwnd, raw_x, raw_y, QO_WIDTH);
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
            let action = {
                let mut ctrl = cell.borrow_mut();
                let active = ctrl.active;
                ctrl.active = QoHit::None;
                if active != QoHit::None {
                    let (raw_x, raw_y) = ctrl.dip(lparam);
                    if raw_y >= chrome::TITLEBAR_HEIGHT
                        && ctrl.hit_test(raw_x, raw_y - chrome::TITLEBAR_HEIGHT) == active
                    {
                        ctrl.handle_click(active)
                    } else {
                        ctrl.repaint();
                        QoAction::None
                    }
                } else {
                    QoAction::None
                }
            };
            flush_qo_taskbar(hwnd);
            run_qo_action(hwnd, action);
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                let mut ctrl = cell.borrow_mut();
                if ctrl.pw_modal_visible {
                    let action = ctrl.cancel_pw();
                    drop(ctrl);
                    flush_qo_taskbar(hwnd);
                    run_qo_action(hwnd, action);
                } else {
                    if let Some(token) = &ctrl.cancel_token {
                        token.cancel();
                    }
                    drop(ctrl);
                    close_default_apps_if_open();
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
            let is_repeat = (lparam.0 & (1 << 30)) != 0;
            let mod_down = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0
                || (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0
                || (GetKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0
                || (GetKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0;
            if !is_repeat && !mod_down && (vk == VK_A.0 || vk == VK_D.0) {
                let action = {
                    let mut ctrl = cell.borrow_mut();
                    if ctrl.pw_modal_visible {
                        QoAction::None
                    } else if vk == VK_A.0 && !ctrl.extracting {
                        ctrl.handle_click(QoHit::BtnUnzip)
                    } else if vk == VK_D.0 {
                        ctrl.handle_click(QoHit::BtnOpenWith)
                    } else {
                        QoAction::None
                    }
                };
                flush_qo_taskbar(hwnd);
                run_qo_action(hwnd, action);
                return LRESULT(0);
            }
        }
        WM_TIMER => {
            if wparam.0 == TIMER_QO_ANIM {
                let mut ctrl = cell.borrow_mut();
                let now = Instant::now();
                let dt = now.saturating_duration_since(ctrl.last_tick).as_secs_f32().clamp(0.001, 0.05);
                ctrl.last_tick = now;
                let lerp = 1.0 - (-dt * 18.0).exp();
                ctrl.anim_ratio += (ctrl.progress_ratio - ctrl.anim_ratio) * lerp;
                ctrl.sync_anim();
                ctrl.repaint();
                return LRESULT(0);
            }
        }
        WM_QO_EVENT | WM_QO_CACHE_READY => {
            let action = cell.borrow_mut().drain_events();
            flush_qo_taskbar(hwnd);
            run_qo_action(hwnd, action);
            return LRESULT(0);
        }
        WM_QO_SETTINGS_CHANGED => {
            let mut ctrl = cell.borrow_mut();
            ctrl.reload_managers();
            ctrl.repaint();
            return LRESULT(0);
        }
        WM_QO_PW_SUBMIT => {
            let action = cell.borrow_mut().submit_pw();
            flush_qo_taskbar(hwnd);
            run_qo_action(hwnd, action);
            return LRESULT(0);
        }
        WM_QO_PW_CANCEL => {
            let action = cell.borrow_mut().cancel_pw();
            flush_qo_taskbar(hwnd);
            run_qo_action(hwnd, action);
            return LRESULT(0);
        }
        WM_CLOSE => {
            let ctrl = cell.borrow();
            if let Some(token) = &ctrl.cancel_token {
                token.cancel();
            }
            drop(ctrl);
            close_default_apps_if_open();
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }
        WM_DESTROY => {
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut RefCell<QuickOpenController>;
            if !ptr.is_null() {
                let ctrl = Box::from_raw(ptr).into_inner();
                let _ = DeleteObject(ctrl.edit_bg_brush.into());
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
            if crate::taskbar::is_button_created_message(msg) {
                cell.borrow_mut().taskbar.handle_button_created_msg(msg);
                flush_qo_taskbar(hwnd);
                return LRESULT(0);
            }
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn flush_qo_taskbar(hwnd: HWND) {
    loop {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<QuickOpenController>;
        if ptr.is_null() {
            break;
        }
        let Some(sync) = (*ptr).borrow_mut().taskbar.begin_sync() else {
            break;
        };
        let done = sync.run();
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<QuickOpenController>;
        if ptr.is_null() {
            break;
        }
        if !(*ptr).borrow_mut().taskbar.finish_sync(done) {
            break;
        }
    }
}

unsafe fn open_pw_edit_control(hwnd: HWND) {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<QuickOpenController>;
    if ptr.is_null() {
        return;
    }
    let (existing_edit, family, s) = {
        let ctrl = (*ptr).borrow();
        (ctrl.pw_edit_hwnd, resolve_font(&ctrl.dwrite), ctrl.dpi_scale())
    };
    let edit = if let Some(h) = existing_edit {
        h
    } else {
        let hinstance = GetModuleHandleW(None).unwrap();
        let font = CreateFontW(
            -(13.0 * s).round() as i32,
            0, 0, 0, 400, 0, 0, 0,
            DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            &family,
        );
        let created = CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            PCWSTR::null(),
            WS_CHILD | WS_TABSTOP | WINDOW_STYLE((ES_AUTOHSCROLL | ES_PASSWORD) as u32),
            0, 0, 100, 20,
            Some(hwnd),
            None,
            Some(hinstance.into()),
            None,
        )
        .expect("Failed to create password input");
        SendMessageW(created, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        let _ = SetWindowSubclass(created, Some(pw_edit_subclass), 1, hwnd.0 as usize);
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<QuickOpenController>;
        if ptr.is_null() {
            return;
        }
        let mut ctrl = (*ptr).borrow_mut();
        ctrl.pw_edit_font = Some(font);
        ctrl.pw_edit_hwnd = Some(created);
        created
    };
    let (_, input_r, _, _) = pw_modal_rects();
    let _ = SetWindowTextW(edit, w!(""));
    let _ = SetWindowPos(
        edit,
        None,
        ((input_r.left + 8.0) * s).round() as i32,
        ((input_r.top + chrome::TITLEBAR_HEIGHT + 6.0) * s).round() as i32,
        ((input_r.right - input_r.left - 16.0) * s).round() as i32,
        ((input_r.bottom - input_r.top - 12.0) * s).round() as i32,
        SWP_NOZORDER,
    );
    let _ = ShowWindow(edit, SW_SHOW);
    let _ = SetFocus(Some(edit));
}

unsafe fn close_pw_edit_control(hwnd: HWND) {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<QuickOpenController>;
    if ptr.is_null() {
        return;
    }
    let edit_opt = (*ptr).borrow().pw_edit_hwnd;
    if let Some(edit) = edit_opt {
        let _ = ShowWindow(edit, SW_HIDE);
        let _ = SetFocus(Some(hwnd));
    }
}

unsafe fn focus_pw_edit_control(hwnd: HWND) {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<QuickOpenController>;
    if ptr.is_null() {
        return;
    }
    let edit_opt = (*ptr).borrow().pw_edit_hwnd;
    if let Some(edit) = edit_opt {
        let _ = SetFocus(Some(edit));
    }
}

unsafe fn run_qo_action(hwnd: HWND, action: QoAction) {
    match action {
        QoAction::Close => {
            close_default_apps_if_open();
            let _ = DestroyWindow(hwnd);
        }
        QoAction::OpenSettings => {
            open_or_focus_default_apps(Some(hwnd), WM_QO_SETTINGS_CHANGED);
        }
        QoAction::OpenFolderAndClose(folder) => {
            open_in_file_manager(&folder);
            close_default_apps_if_open();
            let _ = DestroyWindow(hwnd);
        }
        QoAction::OpenPwEdit => open_pw_edit_control(hwnd),
        QoAction::ClosePwEdit => close_pw_edit_control(hwnd),
        QoAction::FocusPwEdit => focus_pw_edit_control(hwnd),
        QoAction::None => {}
    }
}

fn identity() -> Matrix3x2 {
    Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 0.0, M32: 0.0 }
}

unsafe fn draw_box(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    r: D2D_RECT_F,
    radius: f32,
    fill: D2D1_COLOR_F,
    border: D2D1_COLOR_F,
    border_w: f32,
) {
    brush.SetColor(&fill);
    rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, brush);
    if border_w > 0.0 {
        let inset = border_w * 0.5;
        brush.SetColor(&border);
        rt.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: rect(r.left + inset, r.top + inset, r.right - inset, r.bottom - inset),
                radiusX: (radius - inset).max(0.0),
                radiusY: (radius - inset).max(0.0),
            },
            brush,
            border_w,
            None,
        );
    }
}

unsafe fn draw_text(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    fmt: &IDWriteTextFormat,
    text: &str,
    r: D2D_RECT_F,
    color: D2D1_COLOR_F,
) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    brush.SetColor(&color);
    rt.DrawText(&wide, fmt, &r, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
}

fn resolve_font(dwrite: &IDWriteFactory) -> HSTRING {
    unsafe {
        let mut coll = None;
        if dwrite.GetSystemFontCollection(&mut coll, false).is_ok() {
            if let Some(c) = coll {
                let name = HSTRING::from("Segoe UI Variable Text");
                let mut idx = 0u32;
                let mut exists = BOOL(0);
                if c.FindFamilyName(&name, &mut idx, &mut exists).is_ok() && exists.as_bool() {
                    return name;
                }
            }
        }
    }
    HSTRING::from("Segoe UI")
}

fn make_fmt(
    dwrite: &IDWriteFactory,
    family: &HSTRING,
    weight: DWRITE_FONT_WEIGHT,
    size: f32,
    align: DWRITE_TEXT_ALIGNMENT,
    valign: DWRITE_PARAGRAPH_ALIGNMENT,
) -> windows_core::Result<IDWriteTextFormat> {
    unsafe {
        let fmt = dwrite.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!(""))?;
        fmt.SetTextAlignment(align)?;
        fmt.SetParagraphAlignment(valign)?;
        Ok(fmt)
    }
}
