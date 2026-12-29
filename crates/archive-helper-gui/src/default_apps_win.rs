use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1PathGeometry,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINE_JOIN_ROUND,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, GetMonitorInfoW, InvalidateRect,
    MonitorFromPoint, UpdateWindow, HBRUSH, MONITORINFO, MONITOR_DEFAULTTOPRIMARY, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, GetClientRect, GetWindowLongPtrW,
    KillTimer, LoadCursorW, PostMessageW, RegisterClassExW, SendMessageW, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, ShowWindow, CW_USEDEFAULT, GWLP_USERDATA,
    HICON, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, SW_RESTORE, SW_SHOW, WM_ACTIVATE,
    WM_APP, WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCACTIVATE, WM_NCHITTEST,
    WM_NCMOUSEMOVE, WM_PAINT, WM_SETCURSOR, WM_SETICON, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CAPTION,
    WS_EX_APPWINDOW, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};
use windows_core::{w, BOOL, HSTRING};
use windows_numerics::{Matrix3x2, Vector2};

use crate::chrome::{self, ChromeHit, ChromeState};
use crate::icon_cache::{draw_bitmap_in_rect, D2dIconCache};
use crate::managers::{
    apply_all_to_manager, apply_extension_default, current_identity, custom_manager_id,
    detect_installed_managers, ext_requires_settings, inspect_registration_state,
    is_other_mode_registered, query_os_default_manager_id, register_archive_helper_hkcu,
    resolve_desired_manager, shorten_path_middle, unregister_archive_helper_hkcu, ApplyOutcome,
    ArchiveManager, ExtensionGroup, RegistrationState, ALL_EXTENSIONS,
};
use crate::updater::InstallMode;
use crate::settings::{AppSettings, CustomManagerEntry, QuickOpenCache};
use crate::svg_path::build_svg_path_geometry;
use crate::ui_types::{pt_in_rect, rect, rgb, rgba};

const ICON_ICO: &[u8] = include_bytes!("../icons/icon.ico");
const DA_WIDTH: f32 = 790.0;
const DA_HEIGHT: f32 = 616.0;
const WM_DA_PICKED_EXE: u32 = WM_APP + 20;
const TIMER_DA_ANIM: usize = 11;
const TIMER_DA_POPUP_CLOSE: usize = 12;

const CLOSE_SVG: &str = "M 4,4 L 12,12 M 12,4 L 4,12";
const REFRESH_SVG: &str = "M 20,11 A 8,8 0 1 1 17.6,5.3 L 20,8 M 20,3 L 20,8 L 15,8";
const EYE_OFF_SVG: &str = "M 3,3 L 21,21 M 10.6,10.6 A 2,2 0 0 0 13.4,13.4 M 9.9,5.1 A 10,10 0 0 1 12,5 C 17,5 21,9 22,12 A 11,11 0 0 1 19.6,15.6 M 6.6,6.6 A 11,11 0 0 0 2,12 C 3,15 7,19 12,19 A 9.6,9.6 0 0 0 15.8,18.2";
const LOCK_SVG: &str = "M 7,11 L 17,11 A 2,2 0 0 1 19,13 L 19,19 A 2,2 0 0 1 17,21 L 7,21 A 2,2 0 0 1 5,19 L 5,13 A 2,2 0 0 1 7,11 Z M 8,11 L 8,7 A 4,4 0 0 1 16,7 L 16,11";

// Layout constants (DIPs)
const BANNER_RECT: D2D_RECT_F = rect(18.0, 56.0, 772.0, 88.0);
const BTN_BANNER_CLEAR_RECT: D2D_RECT_F = rect(684.0, 61.0, 764.0, 83.0);
const BTN_BANNER_PRIMARY_RECT: D2D_RECT_F = rect(560.0, 61.0, 678.0, 83.0);

const GRID_RECT: D2D_RECT_F = rect(18.0, 96.0, 772.0, 458.0);
const EXT_COL_W: f32 = 124.0;
const HEADER_H: f32 = 56.0;
const APPLY_ALL_H: f32 = 40.0;
const GROUP_HDR_H: f32 = 26.0;
const ROW_H: f32 = 34.0;
const SCROLLBAR_W: f32 = 7.0;

const BTN_REFRESH_RECT: D2D_RECT_F = rect(736.0, 14.0, 772.0, 46.0);
const BTN_REGISTER_RECT: D2D_RECT_F = rect(588.0, 14.0, 728.0, 46.0);
const BTN_HIDDEN_RECT: D2D_RECT_F = rect(478.0, 14.0, 580.0, 46.0);

fn confirm_modal_rects() -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
    let w = 472.0;
    let h = 172.0;
    let left = (DA_WIDTH - w) * 0.5;
    let top = (DA_HEIGHT - h) * 0.5;
    let box_r = rect(left, top, left + w, top + h);
    let confirm_r = rect(left + w - 16.0 - 134.0, top + h - 16.0 - 28.0, left + w - 16.0, top + h - 16.0);
    let cancel_r = rect(confirm_r.left - 8.0 - 72.0, confirm_r.top, confirm_r.left - 8.0, confirm_r.bottom);
    (box_r, cancel_r, confirm_r)
}

static ACTIVE_DA_HWND: AtomicIsize = AtomicIsize::new(0);
static DA_CLASS_REGISTERED: std::sync::Once = std::sync::Once::new();

#[derive(Clone, Debug, PartialEq, Eq)]
enum ConfirmKind {
    RegisterPortableWarning,
    OverwriteToCurrent,
    UnregisterOther,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DaHit {
    None,
    BtnRefresh,
    BtnRegister,
    BtnBannerPrimary,
    BtnBannerClear,
    BtnHidden,
    HiddenPopup,
    HiddenItem(String),
    BtnUnhideAll,
    ColHide(String),
    ApplyAll(String),
    Cell(usize, String), // (ext index in ALL_EXTENSIONS, manager id)
    VScrollbar,
    HScrollbar,
    DesiredChip(String),
    CustomRemove(String),
    BtnAddCustom,
    ConfirmCancel,
    ConfirmOk,
}

enum DaPendingAction {
    None,
    Register,
    Unregister,
    ApplyAll(ArchiveManager),
    ApplyExt(&'static str, ArchiveManager),
}

enum DaEvent {
    PickedExe(Option<String>),
}

struct GridRowItem {
    is_group: bool,
    group: ExtensionGroup,
    ext_index: usize,
    y_top: f32,
    height: f32,
}

struct DefaultAppsController {
    hwnd: HWND,
    notify_hwnd: Option<HWND>,
    notify_msg: u32,
    bg_brush: HBRUSH,
    icon_small: Option<HICON>,
    icon_big: Option<HICON>,

    d2d_factory: ID2D1Factory,
    rt: Option<ID2D1HwndRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    icon_cache: D2dIconCache,
    round_stroke: ID2D1StrokeStyle,
    geom_close: ID2D1PathGeometry,
    geom_refresh: ID2D1PathGeometry,
    geom_eye_off: ID2D1PathGeometry,
    geom_lock: ID2D1PathGeometry,

    fmt_title: IDWriteTextFormat,
    fmt_badge: IDWriteTextFormat,
    fmt_btn: IDWriteTextFormat,
    fmt_hdr: IDWriteTextFormat,
    fmt_ext: IDWriteTextFormat,
    fmt_group: IDWriteTextFormat,
    fmt_small: IDWriteTextFormat,
    fmt_status: IDWriteTextFormat,
    fmt_chrome_title: IDWriteTextFormat,

    settings: AppSettings,
    managers: Vec<ArchiveManager>,
    os_defaults: HashMap<String, Option<String>>,
    protected_exts: HashSet<&'static str>,
    reg_state: RegistrationState,
    other_mode_registered: bool,
    confirm_modal: Option<ConfirmKind>,
    status_text: String,
    status_is_error: bool,

    scroll_y: f32,
    scroll_x: f32,
    rows: Vec<GridRowItem>,
    total_rows_h: f32,

    hidden_popup_open: bool,
    hidden_popup_alpha: f32,
    anim_timer_active: bool,
    last_tick: Instant,

    hover: DaHit,
    v_dragging: bool,
    v_drag_offset: f32,
    h_dragging: bool,
    h_drag_offset: f32,
    tracking_mouse: bool,
    chrome: ChromeState,

    evt_rx: Receiver<DaEvent>,
    evt_tx: mpsc::Sender<DaEvent>,
}

pub fn open_or_focus_default_apps(notify_hwnd: Option<HWND>, notify_msg: u32) {
    let existing = ACTIVE_DA_HWND.load(Ordering::SeqCst);
    if existing != 0 {
        let hwnd = HWND(existing as *mut _);
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }

    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap();
        let class_name = w!("ArchiveHelperDefaultAppsClass");
        DA_CLASS_REGISTERED.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(da_wnd_proc),
                hInstance: hinstance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });

        let sys_dpi = GetDpiForSystem();
        let scale = if sys_dpi > 0 { sys_dpi as f32 / 96.0 } else { 1.0 };
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let ex_style = WS_EX_APPWINDOW;
        let win_w = (DA_WIDTH * scale).round() as i32;
        let win_h = ((DA_HEIGHT + chrome::TITLEBAR_HEIGHT) * scale).round() as i32;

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

        let bg_brush = CreateSolidBrush(COLORREF(0x00161616));
        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            class_name,
            w!("Archive Helper — Default Apps"),
            style,
            x,
            y,
            win_w,
            win_h,
            None,
            None,
            Some(hinstance.into()),
            None,
        ) else {
            let _ = DeleteObject(bg_brush.into());
            return;
        };

        let rounded_corners = chrome::apply_window_frame(hwnd);

        let (icon_small, icon_big) = crate::load_ico_pair(ICON_ICO);
        if let Some(ic) = icon_small {
            SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(ic.0 as isize)));
        }
        if let Some(ic) = icon_big {
            SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(ic.0 as isize)));
        }

        let Ok(ctrl) = DefaultAppsController::new(
            hwnd,
            notify_hwnd,
            notify_msg,
            bg_brush,
            icon_small,
            icon_big,
            rounded_corners,
        ) else {
            let _ = DestroyWindow(hwnd);
            let _ = DeleteObject(bg_brush.into());
            return;
        };

        let ptr = Box::into_raw(Box::new(RefCell::new(ctrl)));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        ACTIVE_DA_HWND.store(hwnd.0 as isize, Ordering::SeqCst);

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
    }
}

pub fn close_default_apps_if_open() {
    let existing = ACTIVE_DA_HWND.load(Ordering::SeqCst);
    if existing != 0 {
        unsafe {
            let _ = DestroyWindow(HWND(existing as *mut _));
        }
    }
}

impl DefaultAppsController {
    fn new(
        hwnd: HWND,
        notify_hwnd: Option<HWND>,
        notify_msg: u32,
        bg_brush: HBRUSH,
        icon_small: Option<HICON>,
        icon_big: Option<HICON>,
        rounded_corners: bool,
    ) -> windows_core::Result<Self> {
        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let family = resolve_font(&dwrite);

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

        let fmt_title = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_SEMI_BOLD, 18.0, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_badge = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_MEDIUM, 10.5, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_btn = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_MEDIUM, 12.0, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_hdr = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_SEMI_BOLD, 11.5, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_ext = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_MEDIUM, 12.5, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_group = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_SEMI_BOLD, 11.0, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_small = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_NORMAL, 11.0, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_status = make_fmt(&dwrite, &family, DWRITE_FONT_WEIGHT_NORMAL, 11.5, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let fmt_chrome_title = chrome::create_title_format(&dwrite)?;
        unsafe {
            let _ = fmt_hdr.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let _ = fmt_small.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let _ = fmt_status.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        }

        let (evt_tx, evt_rx) = mpsc::channel();
        let settings = AppSettings::load();
        let mut rows = Vec::new();
        let mut y = 0.0f32;
        rows.push(GridRowItem { is_group: true, group: ExtensionGroup::Standard, ext_index: 0, y_top: y, height: GROUP_HDR_H });
        y += GROUP_HDR_H;
        for (i, spec) in ALL_EXTENSIONS.iter().enumerate() {
            if spec.group == ExtensionGroup::Standard {
                rows.push(GridRowItem { is_group: false, group: spec.group, ext_index: i, y_top: y, height: ROW_H });
                y += ROW_H;
            }
        }
        rows.push(GridRowItem { is_group: true, group: ExtensionGroup::Predicted, ext_index: 0, y_top: y, height: GROUP_HDR_H + 2.0 });
        y += GROUP_HDR_H + 2.0;
        for (i, spec) in ALL_EXTENSIONS.iter().enumerate() {
            if spec.group == ExtensionGroup::Predicted {
                rows.push(GridRowItem { is_group: false, group: spec.group, ext_index: i, y_top: y, height: ROW_H });
                y += ROW_H;
            }
        }

        let mut this = Self {
            hwnd,
            notify_hwnd,
            notify_msg,
            bg_brush,
            icon_small,
            icon_big,
            geom_close: build_svg_path_geometry(&d2d_factory, CLOSE_SVG)?,
            geom_refresh: build_svg_path_geometry(&d2d_factory, REFRESH_SVG)?,
            geom_eye_off: build_svg_path_geometry(&d2d_factory, EYE_OFF_SVG)?,
            geom_lock: build_svg_path_geometry(&d2d_factory, LOCK_SVG)?,
            d2d_factory,
            rt: None,
            brush: None,
            icon_cache: D2dIconCache::new(),
            round_stroke,
            fmt_title,
            fmt_badge,
            fmt_btn,
            fmt_hdr,
            fmt_ext,
            fmt_group,
            fmt_small,
            fmt_status,
            fmt_chrome_title,
            settings,
            managers: Vec::new(),
            os_defaults: HashMap::new(),
            protected_exts: HashSet::new(),
            reg_state: inspect_registration_state(),
            other_mode_registered: false,
            confirm_modal: None,
            status_text: "Click an icon to change its Windows default app.".to_string(),
            status_is_error: false,
            scroll_y: 0.0,
            scroll_x: 0.0,
            rows,
            total_rows_h: y,
            hidden_popup_open: false,
            hidden_popup_alpha: 0.0,
            anim_timer_active: false,
            last_tick: Instant::now(),
            hover: DaHit::None,
            v_dragging: false,
            v_drag_offset: 0.0,
            h_dragging: false,
            h_drag_offset: 0.0,
            tracking_mouse: false,
            chrome: ChromeState::new("Archive Helper — Default Apps", rounded_corners),
            evt_rx,
            evt_tx,
        };
        this.refresh_system_state();
        this.ensure_rt()?;
        Ok(this)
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

    fn persist_quick_cache(&self) {
        let desired = resolve_desired_manager(
            &self.managers,
            self.settings.desired_manager_id.as_deref(),
        );
        let mut cache = QuickOpenCache::load();
        cache.desired_id = desired.map(|m| m.id.clone());
        cache.desired_name = desired.map(|m| m.name.clone());
        cache.desired_exe_path = desired.map(|m| m.exe_path.clone());
        cache.save();
        if let Some(m) = desired {
            let exe = m.exe_path.clone();
            std::thread::spawn(move || {
                let _ = crate::icon_cache::load_exe_icon_raw(&exe);
            });
        }
    }

    fn refresh_system_state(&mut self) {
        self.managers = detect_installed_managers(&self.settings.custom_managers);
        self.persist_quick_cache();
        self.reg_state = inspect_registration_state();
        self.other_mode_registered = is_other_mode_registered();
        self.os_defaults.clear();
        self.protected_exts.clear();
        for spec in ALL_EXTENSIONS {
            let id = query_os_default_manager_id(spec.ext, &self.managers);
            self.os_defaults.insert(spec.ext.to_string(), id);
            if ext_requires_settings(spec.ext) {
                self.protected_exts.insert(spec.ext);
            }
        }
        let max_sx = self.max_scroll_x();
        if self.scroll_x > max_sx {
            self.scroll_x = max_sx;
        }
        if self.hidden_managers().is_empty() {
            self.hidden_popup_open = false;
        }
    }

    fn visible_managers(&self) -> Vec<&ArchiveManager> {
        self.managers
            .iter()
            .filter(|m| m.is_ah || !self.settings.hidden_managers.iter().any(|h| h == &m.id))
            .collect()
    }

    fn hidden_managers(&self) -> Vec<&ArchiveManager> {
        self.managers
            .iter()
            .filter(|m| !m.is_ah && self.settings.hidden_managers.iter().any(|h| h == &m.id))
            .collect()
    }

    fn grid_body_rect(&self) -> D2D_RECT_F {
        rect(
            GRID_RECT.left,
            GRID_RECT.top + HEADER_H + APPLY_ALL_H,
            GRID_RECT.right - SCROLLBAR_W - 2.0,
            GRID_RECT.bottom - SCROLLBAR_W - 2.0,
        )
    }

    fn mgr_area_rect(&self) -> D2D_RECT_F {
        rect(
            GRID_RECT.left + EXT_COL_W,
            GRID_RECT.top,
            GRID_RECT.right - SCROLLBAR_W - 2.0,
            GRID_RECT.bottom - SCROLLBAR_W - 2.0,
        )
    }

    fn col_width(&self) -> f32 {
        let count = self.visible_managers().len().max(1);
        let avail = self.mgr_area_rect().right - self.mgr_area_rect().left;
        if count <= 6 {
            (avail / count as f32).max(90.0)
        } else {
            102.0
        }
    }

    fn max_scroll_y(&self) -> f32 {
        let body = self.grid_body_rect();
        (self.total_rows_h - (body.bottom - body.top)).max(0.0)
    }

    fn max_scroll_x(&self) -> f32 {
        let count = self.visible_managers().len();
        let total_w = count as f32 * self.col_width();
        let avail = self.mgr_area_rect().right - self.mgr_area_rect().left;
        (total_w - avail).max(0.0)
    }

    fn v_thumb_rect(&self) -> D2D_RECT_F {
        let max_s = self.max_scroll_y();
        if max_s <= 0.0 {
            return rect(0.0, 0.0, 0.0, 0.0);
        }
        let body = self.grid_body_rect();
        let track_h = body.bottom - body.top;
        let thumb_h = ((track_h / self.total_rows_h) * track_h).max(24.0);
        let frac = (self.scroll_y / max_s).clamp(0.0, 1.0);
        let top = body.top + frac * (track_h - thumb_h);
        rect(GRID_RECT.right - SCROLLBAR_W - 1.0, top, GRID_RECT.right - 1.0, top + thumb_h)
    }

    fn h_thumb_rect(&self) -> D2D_RECT_F {
        let max_s = self.max_scroll_x();
        if max_s <= 0.0 {
            return rect(0.0, 0.0, 0.0, 0.0);
        }
        let area = self.mgr_area_rect();
        let track_w = area.right - area.left;
        let total_w = self.visible_managers().len() as f32 * self.col_width();
        let thumb_w = ((track_w / total_w) * track_w).max(30.0);
        let frac = (self.scroll_x / max_s).clamp(0.0, 1.0);
        let left = area.left + frac * (track_w - thumb_w);
        rect(left, GRID_RECT.bottom - SCROLLBAR_W - 1.0, left + thumb_w, GRID_RECT.bottom - 1.0)
    }

    fn hidden_popup_layout(&self) -> (D2D_RECT_F, Vec<(String, D2D_RECT_F)>, D2D_RECT_F) {
        let hidden = self.hidden_managers();
        let pop_w = 210.0;
        let pop_right = BTN_HIDDEN_RECT.right;
        let pop_left = pop_right - pop_w;
        let pop_top = BTN_HIDDEN_RECT.bottom + 6.0;
        let item_h = 30.0;
        let footer_h = 30.0;
        let pad = 6.0;
        let mut items = Vec::with_capacity(hidden.len());
        let mut y = pop_top + pad;
        for m in &hidden {
            items.push((m.id.clone(), rect(pop_left + pad, y, pop_right - pad, y + item_h)));
            y += item_h + 2.0;
        }
        let sep_y = y + 4.0;
        let unhide_all_rect = rect(pop_left + pad, sep_y, pop_right - pad, sep_y + footer_h - 4.0);
        let pop_rect = rect(pop_left, pop_top, pop_right, unhide_all_rect.bottom + pad);
        (pop_rect, items, unhide_all_rect)
    }

    fn desired_chips_layout(&self) -> (Vec<(String, D2D_RECT_F, Option<D2D_RECT_F>)>, D2D_RECT_F) {
        let y_top = 502.0;
        let chip_h = 32.0;
        let mut x = 18.0;
        let mut chips = Vec::new();
        for m in self.managers.iter().filter(|m| !m.is_ah) {
            let approx_w = (m.name.len() as f32 * 7.2 + 42.0 + if m.is_custom { 18.0 } else { 0.0 })
                .clamp(78.0, 150.0);
            if x + approx_w > DA_WIDTH - 132.0 {
                break;
            }
            let r = rect(x, y_top, x + approx_w, y_top + chip_h);
            let rm = if m.is_custom {
                Some(rect(r.right - 20.0, r.top + 7.0, r.right - 4.0, r.bottom - 7.0))
            } else {
                None
            };
            chips.push((m.id.clone(), r, rm));
            x += approx_w + 8.0;
        }
        let add_rect = rect(DA_WIDTH - 128.0, y_top, DA_WIDTH - 18.0, y_top + chip_h);
        (chips, add_rect)
    }

    fn dpi_scale(&self) -> f32 {
        unsafe {
            let dpi = GetDpiForWindow(self.hwnd);
            if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 }
        }
    }

    fn dip(&self, lp: LPARAM) -> (f32, f32) {
        let s = self.dpi_scale();
        let x = (lp.0 & 0xFFFF) as i16 as f32 / s;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32 / s;
        (x, y)
    }

    fn hit_test(&self, x: f32, y: f32) -> DaHit {
        if self.confirm_modal.is_some() {
            let (_, cancel_r, confirm_r) = confirm_modal_rects();
            if pt_in_rect(&cancel_r, x, y) {
                return DaHit::ConfirmCancel;
            }
            if pt_in_rect(&confirm_r, x, y) {
                return DaHit::ConfirmOk;
            }
            return DaHit::None;
        }

        let has_hidden = !self.hidden_managers().is_empty();

        // Check hidden-managers hover dropdown first when open
        if has_hidden && self.hidden_popup_alpha > 0.05 {
            let (pop_rect, items, all_rect) = self.hidden_popup_layout();
            if pt_in_rect(&pop_rect, x, y) {
                for (id, r) in items {
                    if pt_in_rect(&r, x, y) {
                        return DaHit::HiddenItem(id);
                    }
                }
                if pt_in_rect(&all_rect, x, y) {
                    return DaHit::BtnUnhideAll;
                }
                return DaHit::HiddenPopup;
            }
        }

        if pt_in_rect(&BTN_REFRESH_RECT, x, y) {
            return DaHit::BtnRefresh;
        }
        if pt_in_rect(&BTN_REGISTER_RECT, x, y) {
            return DaHit::BtnRegister;
        }
        if has_hidden && pt_in_rect(&BTN_HIDDEN_RECT, x, y) {
            return DaHit::BtnHidden;
        }
        if matches!(self.reg_state, RegistrationState::ConflictOther { .. }) {
            if pt_in_rect(&BTN_BANNER_PRIMARY_RECT, x, y) {
                return DaHit::BtnBannerPrimary;
            }
            if pt_in_rect(&BTN_BANNER_CLEAR_RECT, x, y) {
                return DaHit::BtnBannerClear;
            }
        }

        // Scrollbars
        if self.max_scroll_y() > 0.0 {
            let body = self.grid_body_rect();
            let v_track = rect(GRID_RECT.right - SCROLLBAR_W - 2.0, body.top, GRID_RECT.right, body.bottom);
            if pt_in_rect(&v_track, x, y) {
                return DaHit::VScrollbar;
            }
        }
        if self.max_scroll_x() > 0.0 {
            let area = self.mgr_area_rect();
            let h_track = rect(area.left, GRID_RECT.bottom - SCROLLBAR_W - 2.0, area.right, GRID_RECT.bottom);
            if pt_in_rect(&h_track, x, y) {
                return DaHit::HScrollbar;
            }
        }

        let visible = self.visible_managers();
        let col_w = self.col_width();
        let area = self.mgr_area_rect();
        if x >= area.left && x <= area.right && y >= GRID_RECT.top && y <= area.bottom - SCROLLBAR_W {
            let rel_x = x - area.left + self.scroll_x;
            let col_idx = (rel_x / col_w).floor() as isize;
            if col_idx >= 0 && (col_idx as usize) < visible.len() {
                let mgr = visible[col_idx as usize];
                let col_left = area.left + col_idx as f32 * col_w - self.scroll_x;
                // Header hide button (non-AH only)
                if y >= GRID_RECT.top && y <= GRID_RECT.top + HEADER_H {
                    if !mgr.is_ah {
                        let hide_r = rect(col_left + col_w - 22.0, GRID_RECT.top + 4.0, col_left + col_w - 4.0, GRID_RECT.top + 22.0);
                        if pt_in_rect(&hide_r, x, y) {
                            return DaHit::ColHide(mgr.id.clone());
                        }
                    }
                    return DaHit::None;
                }
                // Apply to all row
                let aa_top = GRID_RECT.top + HEADER_H;
                if y >= aa_top && y <= aa_top + APPLY_ALL_H {
                    let cx = col_left + col_w * 0.5;
                    let cy = aa_top + APPLY_ALL_H * 0.5;
                    if (x - cx).hypot(y - cy) <= 17.0 {
                        return DaHit::ApplyAll(mgr.id.clone());
                    }
                    return DaHit::None;
                }
                // Body extension rows
                let body = self.grid_body_rect();
                if y >= body.top && y <= body.bottom {
                    let ry = y - body.top + self.scroll_y;
                    for row in &self.rows {
                        if !row.is_group && ry >= row.y_top && ry <= row.y_top + row.height {
                            let cx = col_left + col_w * 0.5;
                            let cy = body.top + row.y_top + row.height * 0.5 - self.scroll_y;
                            if (x - cx).hypot(y - cy) <= 16.0 {
                                return DaHit::Cell(row.ext_index, mgr.id.clone());
                            }
                            return DaHit::None;
                        }
                    }
                }
            }
        }

        // Bottom desired-manager chips
        let (chips, add_rect) = self.desired_chips_layout();
        for (id, r, rm) in chips {
            if let Some(rm_r) = rm {
                if pt_in_rect(&rm_r, x, y) {
                    return DaHit::CustomRemove(id);
                }
            }
            if pt_in_rect(&r, x, y) {
                return DaHit::DesiredChip(id);
            }
        }
        if pt_in_rect(&add_rect, x, y) {
            return DaHit::BtnAddCustom;
        }

        DaHit::None
    }

    fn sync_anim_timer(&mut self) {
        let need = (self.hidden_popup_open && self.hidden_popup_alpha < 0.999)
            || (!self.hidden_popup_open && self.hidden_popup_alpha > 0.001);
        unsafe {
            if need && !self.anim_timer_active {
                self.last_tick = Instant::now();
                SetTimer(Some(self.hwnd), TIMER_DA_ANIM, 16, None);
                self.anim_timer_active = true;
            } else if !need && self.anim_timer_active {
                let _ = KillTimer(Some(self.hwnd), TIMER_DA_ANIM);
                self.anim_timer_active = false;
            }
        }
    }

    fn show_hidden_popup(&mut self) {
        if self.hidden_managers().is_empty() {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_DA_POPUP_CLOSE);
        }
        if !self.hidden_popup_open {
            self.hidden_popup_open = true;
            self.sync_anim_timer();
            self.repaint();
        }
    }

    fn schedule_hide_popup(&mut self) {
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_DA_POPUP_CLOSE, 420, None);
        }
    }

    fn notify_parent(&self) {
        if let Some(parent) = self.notify_hwnd {
            unsafe {
                let _ = PostMessageW(Some(parent), self.notify_msg, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn repaint(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn set_status(&mut self, msg: String, is_error: bool) {
        self.status_text = msg;
        self.status_is_error = is_error;
    }

    fn handle_click(&mut self, hit: DaHit) -> DaPendingAction {
        match hit {
            DaHit::BtnRefresh => {
                self.refresh_system_state();
                self.set_status("Refreshed installed managers and Windows defaults.".to_string(), false);
            }
            DaHit::BtnRegister => match &self.reg_state {
                RegistrationState::Unregistered {
                    current_mode: InstallMode::Portable,
                    ..
                } => {
                    self.confirm_modal = Some(ConfirmKind::RegisterPortableWarning);
                }
                RegistrationState::Unregistered { .. } => return DaPendingAction::Register,
                RegistrationState::RegisteredCurrent { .. } => return DaPendingAction::Unregister,
                RegistrationState::ConflictOther {
                    missing_on_disk: true,
                    ..
                } => return DaPendingAction::Register,
                RegistrationState::ConflictOther { .. } => {
                    self.confirm_modal = Some(ConfirmKind::OverwriteToCurrent);
                }
            },
            DaHit::BtnBannerPrimary => match &self.reg_state {
                RegistrationState::ConflictOther {
                    missing_on_disk: true,
                    ..
                } => return DaPendingAction::Register,
                RegistrationState::ConflictOther { .. } => {
                    self.confirm_modal = Some(ConfirmKind::OverwriteToCurrent);
                }
                _ => {}
            },
            DaHit::BtnBannerClear => match &self.reg_state {
                RegistrationState::ConflictOther {
                    missing_on_disk: true,
                    ..
                } => return DaPendingAction::Unregister,
                RegistrationState::ConflictOther { .. } => {
                    self.confirm_modal = Some(ConfirmKind::UnregisterOther);
                }
                _ => {}
            },
            DaHit::ConfirmCancel => {
                self.confirm_modal = None;
            }
            DaHit::ConfirmOk => {
                let kind = self.confirm_modal.take();
                match kind {
                    Some(ConfirmKind::RegisterPortableWarning)
                    | Some(ConfirmKind::OverwriteToCurrent) => return DaPendingAction::Register,
                    Some(ConfirmKind::UnregisterOther) => return DaPendingAction::Unregister,
                    None => {}
                }
            }
            DaHit::BtnHidden => {
                if self.hidden_popup_open {
                    self.hidden_popup_open = false;
                } else {
                    self.show_hidden_popup();
                }
            }
            DaHit::HiddenItem(id) => {
                self.settings.hidden_managers.retain(|h| h != &id);
                self.settings.save();
                if self.hidden_managers().is_empty() {
                    self.hidden_popup_open = false;
                }
                let max_sx = self.max_scroll_x();
                if self.scroll_x > max_sx {
                    self.scroll_x = max_sx;
                }
                self.set_status("Unhid manager column.".to_string(), false);
            }
            DaHit::BtnUnhideAll => {
                self.settings.hidden_managers.clear();
                self.settings.save();
                self.hidden_popup_open = false;
                self.set_status("All detected managers are now visible.".to_string(), false);
            }
            DaHit::ColHide(id) => {
                if !self.settings.hidden_managers.iter().any(|h| h == &id) {
                    self.settings.hidden_managers.push(id.clone());
                    self.settings.save();
                    let max_sx = self.max_scroll_x();
                    if self.scroll_x > max_sx {
                        self.scroll_x = max_sx;
                    }
                    let name = self.managers.iter().find(|m| m.id == id).map(|m| m.name.clone()).unwrap_or(id);
                    self.set_status(format!("Hid {name} — hover 'Hidden' at top to restore."), false);
                }
            }
            DaHit::ApplyAll(id) => {
                if let Some(mgr) = self.managers.iter().find(|m| m.id == id).cloned() {
                    return DaPendingAction::ApplyAll(mgr);
                }
            }
            DaHit::Cell(ext_idx, id) => {
                if let (Some(spec), Some(mgr)) = (
                    ALL_EXTENSIONS.get(ext_idx),
                    self.managers.iter().find(|m| m.id == id).cloned(),
                ) {
                    return DaPendingAction::ApplyExt(spec.ext, mgr);
                }
            }
            DaHit::DesiredChip(id) => {
                self.settings.desired_manager_id = Some(id.clone());
                self.settings.save();
                self.persist_quick_cache();
                let name = self.managers.iter().find(|m| m.id == id).map(|m| m.name.clone()).unwrap_or(id);
                self.set_status(format!("Quick-open right button set to: {name}"), false);
                self.notify_parent();
            }
            DaHit::CustomRemove(id) => {
                self.settings
                    .custom_managers
                    .retain(|c| custom_manager_id(&c.exe_path) != id);
                self.settings.hidden_managers.retain(|h| h != &id);
                if self.settings.desired_manager_id.as_deref() == Some(id.as_str()) {
                    self.settings.desired_manager_id = None;
                }
                self.settings.save();
                self.refresh_system_state();
                self.notify_parent();
                self.set_status("Removed custom archive manager.".to_string(), false);
            }
            DaHit::BtnAddCustom => {
                let tx = self.evt_tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                std::thread::spawn(move || {
                    let picked = rfd::FileDialog::new()
                        .set_title("Select Archive Manager Executable")
                        .add_filter("Executable", &["exe"])
                        .pick_file()
                        .map(|p| p.to_string_lossy().into_owned());
                    let _ = tx.send(DaEvent::PickedExe(picked));
                    unsafe {
                        let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_DA_PICKED_EXE, WPARAM(0), LPARAM(0));
                    }
                });
            }
            _ => {}
        }
        self.sync_anim_timer();
        self.repaint();
        DaPendingAction::None
    }

    fn drain_events(&mut self) {
        while let Ok(evt) = self.evt_rx.try_recv() {
            match evt {
                DaEvent::PickedExe(Some(path_str)) => {
                    let stem = std::path::Path::new(&path_str)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Custom")
                        .to_string();
                    let id = custom_manager_id(&path_str);
                    if !self
                        .settings
                        .custom_managers
                        .iter()
                        .any(|c| c.exe_path.eq_ignore_ascii_case(&path_str))
                    {
                        self.settings.custom_managers.push(CustomManagerEntry {
                            name: stem.clone(),
                            exe_path: path_str,
                        });
                    }
                    self.settings.desired_manager_id = Some(id);
                    self.settings.save();
                    self.refresh_system_state();
                    self.notify_parent();
                    self.set_status(format!("Added custom manager: {stem}"), false);
                    self.repaint();
                }
                DaEvent::PickedExe(None) => {}
            }
        }
    }

    fn paint(&mut self) {
        if self.ensure_rt().is_err() {
            return;
        }
        let Some(rt) = self.rt.clone() else { return };
        let Some(brush) = self.brush.clone() else { return };

        let visible: Vec<ArchiveManager> = self.visible_managers().into_iter().cloned().collect();
        let all_managers = self.managers.clone();
        let hidden_count = self.hidden_managers().len();
        let col_w = self.col_width();
        let area = self.mgr_area_rect();
        let body = self.grid_body_rect();
        let active_desired_id = resolve_desired_manager(&all_managers, self.settings.desired_manager_id.as_deref())
            .map(|m| m.id.clone());

        // Pre-warm D2D icon bitmaps before borrowing &self fields during drawing.
        let mut icon_map: HashMap<String, Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap>> =
            HashMap::with_capacity(all_managers.len());
        for mgr in &all_managers {
            let bmp = self.icon_for(&rt, mgr);
            icon_map.insert(mgr.id.clone(), bmp);
        }

        let ah_bmp = self.icon_cache.get_or_create_ah(&rt, ICON_ICO);

        unsafe {
            rt.BeginDraw();
            rt.SetTransform(&identity());
            rt.Clear(Some(&rgb(0x161616)));
            rt.SetTransform(&chrome::client_transform());

            // Top bar
            let (mode_label, mode_bg, mode_border, mode_fg) = match &self.reg_state {
                RegistrationState::Unregistered { current_mode: InstallMode::Portable, .. }
                | RegistrationState::RegisteredCurrent { mode: InstallMode::Portable, .. }
                | RegistrationState::ConflictOther { current_mode: InstallMode::Portable, .. } => {
                    ("Portable", rgb(0x362B1A), rgb(0x7A5722), rgb(0xF2BA63))
                }
                _ => ("Installed", rgb(0x182A20), rgb(0x2E6245), rgb(0x6EE792)),
            };
            draw_text(&rt, &brush, &self.fmt_title, "Default Apps", rect(18.0, 12.0, 140.0, 46.0), rgb(0xEEEEEE));
            draw_box(&rt, &brush, rect(140.0, 20.0, 204.0, 39.0), 4.0, mode_bg, mode_border, 1.0);
            draw_text(&rt, &brush, &self.fmt_badge, mode_label, rect(140.0, 20.0, 204.0, 39.0), mode_fg);
            draw_box(&rt, &brush, rect(212.0, 20.0, 254.0, 39.0), 4.0, rgb(0x232A36), rgb(0x344663), 1.0);
            draw_text(&rt, &brush, &self.fmt_badge, "indev", rect(212.0, 20.0, 254.0, 39.0), rgb(0x7CB8FF));

            // Hidden (N) button when any managers are hidden
            if hidden_count > 0 {
                let hov = matches!(self.hover, DaHit::BtnHidden) || self.hidden_popup_open;
                let bg = if hov { rgb(0x2E2E2E) } else { rgb(0x222222) };
                let border = if self.hidden_popup_open { rgb(0x007ACC) } else if hov { rgb(0x555555) } else { rgb(0x3A3A3A) };
                draw_box(&rt, &brush, BTN_HIDDEN_RECT, 6.0, bg, border, 1.0);
                self.draw_svg_stroke(&rt, &brush, &self.geom_eye_off, (0.0, 0.0, 24.0, 24.0), rect(BTN_HIDDEN_RECT.left + 10.0, BTN_HIDDEN_RECT.top + 9.0, BTN_HIDDEN_RECT.left + 24.0, BTN_HIDDEN_RECT.top + 23.0), rgb(0xCCCCCC), 2.0);
                draw_text(&rt, &brush, &self.fmt_btn, &format!("Hidden ({hidden_count})"), rect(BTN_HIDDEN_RECT.left + 22.0, BTN_HIDDEN_RECT.top, BTN_HIDDEN_RECT.right - 6.0, BTN_HIDDEN_RECT.bottom), rgb(0xEEEEEE));
            }

            // Register / Unregister / Conflict button
            let reg_hov = matches!(self.hover, DaHit::BtnRegister);
            let (reg_bg, reg_border, reg_fg, reg_label) = match &self.reg_state {
                RegistrationState::RegisteredCurrent { mode: InstallMode::Portable, .. } => (
                    if reg_hov { rgb(0x223628) } else { rgb(0x18281D) },
                    rgb(0x28A745),
                    rgb(0x6EE792),
                    "Unregister Portable",
                ),
                RegistrationState::RegisteredCurrent { mode: InstallMode::Installed, .. } => (
                    if reg_hov { rgb(0x223628) } else { rgb(0x18281D) },
                    rgb(0x28A745),
                    rgb(0x6EE792),
                    "Unregister",
                ),
                RegistrationState::Unregistered { current_mode: InstallMode::Portable, .. } => (
                    if reg_hov { rgb(0x213950) } else { rgb(0x182635) },
                    rgb(0x007ACC),
                    rgb(0x7CC4FF),
                    "Register Portable",
                ),
                RegistrationState::Unregistered { current_mode: InstallMode::Installed, .. } => (
                    if reg_hov { rgb(0x213950) } else { rgb(0x182635) },
                    rgb(0x007ACC),
                    rgb(0x7CC4FF),
                    "Register Installed",
                ),
                RegistrationState::ConflictOther { missing_on_disk: true, .. } => (
                    if reg_hov { rgb(0x47351B) } else { rgb(0x332613) },
                    rgb(0xE5A94C),
                    rgb(0xF5C878),
                    "Repair Registration",
                ),
                RegistrationState::ConflictOther { .. } => (
                    if reg_hov { rgb(0x4A2525) } else { rgb(0x331B1B) },
                    rgb(0xE06C75),
                    rgb(0xFF9EA4),
                    "Resolve Conflict",
                ),
            };
            draw_box(&rt, &brush, BTN_REGISTER_RECT, 6.0, reg_bg, reg_border, 1.0);
            draw_text(&rt, &brush, &self.fmt_btn, reg_label, BTN_REGISTER_RECT, reg_fg);

            // Refresh button
            let ref_hov = matches!(self.hover, DaHit::BtnRefresh);
            draw_box(&rt, &brush, BTN_REFRESH_RECT, 6.0, if ref_hov { rgb(0x333333) } else { rgb(0x242424) }, if ref_hov { rgb(0x555555) } else { rgb(0x3A3A3A) }, 1.0);
            self.draw_svg_stroke(&rt, &brush, &self.geom_refresh, (0.0, 0.0, 24.0, 24.0), rect(BTN_REFRESH_RECT.left + 10.0, BTN_REFRESH_RECT.top + 8.0, BTN_REFRESH_RECT.right - 10.0, BTN_REFRESH_RECT.bottom - 8.0), if ref_hov { rgb(0xFFFFFF) } else { rgb(0xDDDDDD) }, 2.1);

            // Explicit Portable/Installed Registration Banner (separate identities: ArchiveHelper vs ArchiveHelperPortable)
            let other_note = if self.other_mode_registered {
                if current_identity().app_name == "ArchiveHelperPortable" {
                    "  (Installed copy also registered separately)"
                } else {
                    "  (Portable copy also registered separately)"
                }
            } else {
                ""
            };
            match &self.reg_state {
                RegistrationState::Unregistered { current_mode: InstallMode::Portable, .. } => {
                    draw_box(&rt, &brush, BANNER_RECT, 6.0, rgb(0x1E1C18), rgb(0x443B28), 1.0);
                    let msg = format!("Not registered — registers as 'ArchiveHelper (Portable)' without affecting an installed copy.{other_note}");
                    draw_text(&rt, &brush, &self.fmt_small, &msg, rect(BANNER_RECT.left + 12.0, BANNER_RECT.top, BANNER_RECT.right - 12.0, BANNER_RECT.bottom), rgb(0xD8BE8B));
                }
                RegistrationState::Unregistered { current_mode: InstallMode::Installed, .. } => {
                    draw_box(&rt, &brush, BANNER_RECT, 6.0, rgb(0x1B1F24), rgb(0x2F3B4A), 1.0);
                    let msg = format!("Installed copy is not registered as 'ArchiveHelper' yet.{other_note}");
                    draw_text(&rt, &brush, &self.fmt_small, &msg, rect(BANNER_RECT.left + 12.0, BANNER_RECT.top, BANNER_RECT.right - 12.0, BANNER_RECT.bottom), rgb(0xA8BED6));
                }
                RegistrationState::RegisteredCurrent { mode: InstallMode::Portable, exe_path } => {
                    draw_box(&rt, &brush, BANNER_RECT, 6.0, rgb(0x16221A), rgb(0x295237), 1.0);
                    let short = shorten_path_middle(exe_path, 46);
                    let msg = format!("Registered as 'ArchiveHelper (Portable)' ({short}) — unregister before moving.{other_note}");
                    draw_text(&rt, &brush, &self.fmt_small, &msg, rect(BANNER_RECT.left + 12.0, BANNER_RECT.top, BANNER_RECT.right - 12.0, BANNER_RECT.bottom), rgb(0x7FE09E));
                }
                RegistrationState::RegisteredCurrent { mode: InstallMode::Installed, exe_path } => {
                    draw_box(&rt, &brush, BANNER_RECT, 6.0, rgb(0x16221A), rgb(0x295237), 1.0);
                    let short = shorten_path_middle(exe_path, 52);
                    let msg = format!("Registered as 'ArchiveHelper' ({short}).{other_note}");
                    draw_text(&rt, &brush, &self.fmt_small, &msg, rect(BANNER_RECT.left + 12.0, BANNER_RECT.top, BANNER_RECT.right - 12.0, BANNER_RECT.bottom), rgb(0x7FE09E));
                }
                RegistrationState::ConflictOther {
                    current_mode,
                    registered_exe,
                    missing_on_disk,
                    ..
                } => {
                    let bg = if *missing_on_disk { rgb(0x2B2214) } else { rgb(0x2C1B1B) };
                    let bd = if *missing_on_disk { rgb(0x8C6226) } else { rgb(0x8C3A3F) };
                    let fg = if *missing_on_disk { rgb(0xF5C878) } else { rgb(0xFF9EA4) };
                    draw_box(&rt, &brush, BANNER_RECT, 6.0, bg, bd, 1.0);
                    let short = shorten_path_middle(registered_exe, 40);
                    let msg = if *missing_on_disk {
                        format!("Broken {} entry (missing exe): {short}", current_identity().app_name)
                    } else if *current_mode == InstallMode::Portable {
                        format!("Conflict: another portable copy owns ArchiveHelperPortable ({short})")
                    } else {
                        format!("Conflict: another copy owns ArchiveHelper ({short})")
                    };
                    draw_text(&rt, &brush, &self.fmt_small, &msg, rect(BANNER_RECT.left + 12.0, BANNER_RECT.top, BTN_BANNER_PRIMARY_RECT.left - 8.0, BANNER_RECT.bottom), fg);

                    let primary_label = if *missing_on_disk {
                        "Register this"
                    } else if *current_mode == InstallMode::Portable {
                        "Use this portable"
                    } else {
                        "Restore installed"
                    };
                    let p_hov = matches!(self.hover, DaHit::BtnBannerPrimary);
                    draw_box(&rt, &brush, BTN_BANNER_PRIMARY_RECT, 4.0, if p_hov { rgb(0x1A8AD4) } else { rgb(0x007ACC) }, rgb(0x007ACC), 1.0);
                    draw_text(&rt, &brush, &self.fmt_badge, primary_label, BTN_BANNER_PRIMARY_RECT, rgb(0xFFFFFF));

                    let clear_label = if *missing_on_disk { "Clean up" } else { "Unregister" };
                    let c_hov = matches!(self.hover, DaHit::BtnBannerClear);
                    draw_box(&rt, &brush, BTN_BANNER_CLEAR_RECT, 4.0, if c_hov { rgb(0x472828) } else { rgb(0x2A2020) }, rgb(0x6E3B3E), 1.0);
                    draw_text(&rt, &brush, &self.fmt_badge, clear_label, BTN_BANNER_CLEAR_RECT, rgb(0xFFAAAA));
                }
            }

            // Grid outer card
            draw_box(&rt, &brush, GRID_RECT, 10.0, rgb(0x1C1C1C), rgb(0x343434), 1.5);

            // Sticky header background
            brush.SetColor(&rgb(0x222222));
            rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect(GRID_RECT.left + 1.0, GRID_RECT.top + 1.0, GRID_RECT.right - 1.0, GRID_RECT.top + HEADER_H), radiusX: 9.0, radiusY: 9.0 }, &brush);
            rt.FillRectangle(&rect(GRID_RECT.left + 1.0, GRID_RECT.top + 18.0, GRID_RECT.right - 1.0, GRID_RECT.top + HEADER_H), &brush);

            draw_text(&rt, &brush, &self.fmt_ext, "Extension", rect(GRID_RECT.left + 16.0, GRID_RECT.top, GRID_RECT.left + EXT_COL_W, GRID_RECT.top + HEADER_H), rgb(0xAAAAAA));

            // Apply-to-all row background
            let aa_top = GRID_RECT.top + HEADER_H;
            brush.SetColor(&rgb(0x252525));
            rt.FillRectangle(&rect(GRID_RECT.left + 1.0, aa_top, GRID_RECT.right - 1.0, aa_top + APPLY_ALL_H), &brush);
            brush.SetColor(&rgb(0x343434));
            rt.DrawLine(Vector2 { X: GRID_RECT.left + 1.0, Y: aa_top }, Vector2 { X: GRID_RECT.right - 1.0, Y: aa_top }, &brush, 1.0, None);
            rt.DrawLine(Vector2 { X: GRID_RECT.left + 1.0, Y: aa_top + APPLY_ALL_H }, Vector2 { X: GRID_RECT.right - 1.0, Y: aa_top + APPLY_ALL_H }, &brush, 1.0, None);
            draw_text(&rt, &brush, &self.fmt_ext, "apply to all", rect(GRID_RECT.left + 16.0, aa_top, GRID_RECT.left + EXT_COL_W, aa_top + APPLY_ALL_H), rgb(0xEEEEEE));

            // Clipped column headers + apply-to-all buttons
            rt.PushAxisAlignedClip(&rect(area.left, GRID_RECT.top, area.right, aa_top + APPLY_ALL_H), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            for (ci, mgr) in visible.iter().enumerate() {
                let col_left = area.left + ci as f32 * col_w - self.scroll_x;
                let col_right = col_left + col_w;
                if col_right < area.left || col_left > area.right {
                    continue;
                }
                let cx = col_left + col_w * 0.5;
                let bmp = icon_map.get(&mgr.id).and_then(|o| o.as_ref());
                let hdr_icon_r = rect(cx - 11.0, GRID_RECT.top + 8.0, cx + 11.0, GRID_RECT.top + 30.0);
                if let Some(b) = bmp {
                    draw_bitmap_in_rect(&rt, b, hdr_icon_r, 1.0);
                }
                draw_text(&rt, &brush, &self.fmt_hdr, &mgr.name, rect(col_left + 4.0, GRID_RECT.top + 32.0, col_right - 4.0, GRID_RECT.top + HEADER_H - 4.0), rgb(0xEAEAEA));

                // Hide button (×) for non-AH columns
                if !mgr.is_ah {
                    let hide_r = rect(col_right - 22.0, GRID_RECT.top + 4.0, col_right - 4.0, GRID_RECT.top + 22.0);
                    let hide_hov = matches!(&self.hover, DaHit::ColHide(id) if id == &mgr.id);
                    if hide_hov {
                        brush.SetColor(&rgba(0xDC3545, 0.25));
                        rt.FillEllipse(&D2D1_ELLIPSE { point: Vector2 { X: (hide_r.left + hide_r.right) * 0.5, Y: (hide_r.top + hide_r.bottom) * 0.5 }, radiusX: 8.0, radiusY: 8.0 }, &brush);
                    }
                    self.draw_svg_stroke(
                        &rt,
                        &brush,
                        &self.geom_close,
                        (0.0, 0.0, 16.0, 16.0),
                        rect(hide_r.left + 4.5, hide_r.top + 4.5, hide_r.right - 4.5, hide_r.bottom - 4.5),
                        if hide_hov { rgb(0xFF6B6B) } else { rgb(0x666666) },
                        2.0,
                    );
                }

                // Apply-to-all icon checkbox
                let all_match = ALL_EXTENSIONS.iter().all(|s| self.os_defaults.get(s.ext).and_then(|v| v.as_deref()) == Some(mgr.id.as_str()));
                let aa_hov = matches!(&self.hover, DaHit::ApplyAll(id) if id == &mgr.id);
                self.draw_icon_radio(&rt, &brush, cx, aa_top + APPLY_ALL_H * 0.5, 14.5, mgr.is_ah, all_match, aa_hov, bmp, &mgr.name);
            }
            rt.PopAxisAlignedClip();

            // Vertical divider after Extension column
            brush.SetColor(&rgb(0x2E2E2E));
            rt.DrawLine(Vector2 { X: area.left, Y: GRID_RECT.top + 1.0 }, Vector2 { X: area.left, Y: GRID_RECT.bottom - 1.0 }, &brush, 1.0, None);

            // Clipped scrollable rows
            rt.PushAxisAlignedClip(&rect(GRID_RECT.left + 1.0, body.top, GRID_RECT.right - SCROLLBAR_W - 2.0, body.bottom), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            for row in &self.rows {
                let ry = body.top + row.y_top - self.scroll_y;
                if ry + row.height < body.top || ry > body.bottom {
                    continue;
                }
                if row.is_group {
                    brush.SetColor(&rgb(0x181818));
                    rt.FillRectangle(&rect(GRID_RECT.left + 1.0, ry, area.right, ry + row.height), &brush);
                    let label = match row.group {
                        ExtensionGroup::Standard => "Standard archives",
                        ExtensionGroup::Predicted => "Predicted (Zip-based)",
                    };
                    draw_text(&rt, &brush, &self.fmt_group, label, rect(GRID_RECT.left + 14.0, ry, area.right - 12.0, ry + row.height), match row.group {
                        ExtensionGroup::Standard => rgb(0x888888),
                        ExtensionGroup::Predicted => rgb(0x7CB8FF),
                    });
                    if row.group == ExtensionGroup::Predicted {
                        let pill_r = rect(166.0, ry + 5.0, 232.0, ry + row.height - 5.0);
                        draw_box(&rt, &brush, pill_r, 4.0, rgb(0x182635), rgb(0x2B4D6E), 1.0);
                        draw_text(&rt, &brush, &self.fmt_badge, "predict ext", pill_r, rgb(0x61AFEF));
                    }
                    continue;
                }

                let spec = &ALL_EXTENSIONS[row.ext_index];
                let row_hov = matches!(&self.hover, DaHit::Cell(i, _) if *i == row.ext_index);
                if row_hov {
                    brush.SetColor(&rgba(0xFFFFFF, 0.03));
                    rt.FillRectangle(&rect(GRID_RECT.left + 1.0, ry, area.right, ry + row.height), &brush);
                }
                brush.SetColor(&rgb(0x272727));
                rt.DrawLine(Vector2 { X: GRID_RECT.left + 1.0, Y: ry + row.height }, Vector2 { X: area.right, Y: ry + row.height }, &brush, 1.0, None);

                draw_text(&rt, &brush, &self.fmt_ext, spec.ext, rect(GRID_RECT.left + 18.0, ry, area.left - 24.0, ry + row.height), rgb(0xE0E0E0));
                if self.protected_exts.contains(spec.ext) {
                    let ly = ry + (row.height - 11.0) * 0.5;
                    self.draw_svg_stroke(
                        &rt,
                        &brush,
                        &self.geom_lock,
                        (0.0, 0.0, 24.0, 24.0),
                        rect(area.left - 22.0, ly, area.left - 11.0, ly + 11.0),
                        rgb(0x6E6E6E),
                        2.1,
                    );
                }

                let cur_id = self.os_defaults.get(spec.ext).and_then(|v| v.as_deref());
                for (ci, mgr) in visible.iter().enumerate() {
                    let col_left = area.left + ci as f32 * col_w - self.scroll_x;
                    if col_left + col_w < area.left || col_left > area.right {
                        continue;
                    }
                    let cx = col_left + col_w * 0.5;
                    let cy = ry + row.height * 0.5;
                    let selected = cur_id == Some(mgr.id.as_str());
                    let hov = matches!(&self.hover, DaHit::Cell(i, id) if *i == row.ext_index && id == &mgr.id);
                    let bmp = icon_map.get(&mgr.id).and_then(|o| o.as_ref());
                    self.draw_icon_radio(&rt, &brush, cx, cy, 13.5, mgr.is_ah, selected, hov, bmp, &mgr.name);
                }
            }
            rt.PopAxisAlignedClip();

            // Vertical & Horizontal scrollbars
            if self.max_scroll_y() > 0.0 {
                let thumb = self.v_thumb_rect();
                brush.SetColor(&if self.v_dragging || matches!(self.hover, DaHit::VScrollbar) { rgb(0x666666) } else { rgb(0x424242) });
                rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: thumb, radiusX: 3.0, radiusY: 3.0 }, &brush);
            }
            if self.max_scroll_x() > 0.0 {
                let thumb = self.h_thumb_rect();
                brush.SetColor(&if self.h_dragging || matches!(self.hover, DaHit::HScrollbar) { rgb(0x666666) } else { rgb(0x424242) });
                rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: thumb, radiusX: 3.0, radiusY: 3.0 }, &brush);
            }

            // Desired Quick-Open manager section below the scrolling grid
            draw_text(&rt, &brush, &self.fmt_group, "Quick-open button (2nd action when opening an archive)", rect(18.0, 474.0, 620.0, 494.0), rgb(0xBBBBBB));
            let (chips, add_rect) = self.desired_chips_layout();
            for (id, r, rm) in chips {
                if let Some(mgr) = all_managers.iter().find(|m| m.id == id) {
                    let selected = active_desired_id.as_deref() == Some(id.as_str());
                    let hov = matches!(&self.hover, DaHit::DesiredChip(h) if h == &id);
                    let (bg, border) = if selected {
                        (rgb(0x14283B), rgb(0x007ACC))
                    } else if hov {
                        (rgb(0x2B2B2B), rgb(0x555555))
                    } else {
                        (rgb(0x202020), rgb(0x383838))
                    };
                    draw_box(&rt, &brush, r, 6.0, bg, border, if selected { 1.5 } else { 1.0 });
                    if let Some(b) = icon_map.get(&mgr.id).and_then(|o| o.as_ref()) {
                        draw_bitmap_in_rect(&rt, b, rect(r.left + 8.0, r.top + 7.0, r.left + 26.0, r.top + 25.0), 1.0);
                    }
                    let txt_right = if rm.is_some() { r.right - 22.0 } else { r.right - 6.0 };
                    draw_text(&rt, &brush, &self.fmt_small, &mgr.name, rect(r.left + 32.0, r.top, txt_right, r.bottom), if selected { rgb(0xFFFFFF) } else { rgb(0xDDDDDD) });
                    if let Some(rm_r) = rm {
                        let rm_hov = matches!(&self.hover, DaHit::CustomRemove(h) if h == &id);
                        self.draw_svg_stroke(&rt, &brush, &self.geom_close, (0.0, 0.0, 16.0, 16.0), rect(rm_r.left + 3.5, rm_r.top + 4.5, rm_r.right - 3.5, rm_r.bottom - 4.5), if rm_hov { rgb(0xFF6B6B) } else { rgb(0x888888) }, 2.0);
                    }
                }
            }

            let add_hov = matches!(self.hover, DaHit::BtnAddCustom);
            draw_box(&rt, &brush, add_rect, 6.0, if add_hov { rgb(0x2E2E2E) } else { rgb(0x202020) }, if add_hov { rgb(0x007ACC) } else { rgb(0x3A3A3A) }, 1.0);
            draw_text(&rt, &brush, &self.fmt_btn, "+ Custom .exe", add_rect, rgb(0xDDDDDD));

            // Bottom status text + OS protection legend
            draw_text(
                &rt,
                &brush,
                &self.fmt_status,
                &self.status_text,
                rect(18.0, 548.0, DA_WIDTH - 18.0, 574.0),
                if self.status_is_error { rgb(0xFF6B6B) } else { rgb(0x8E8E8E) },
            );
            self.draw_svg_stroke(
                &rt,
                &brush,
                &self.geom_lock,
                (0.0, 0.0, 24.0, 24.0),
                rect(18.0, 581.0, 29.0, 592.0),
                rgb(0x6E6E6E),
                2.0,
            );
            draw_text(
                &rt,
                &brush,
                &self.fmt_small,
                "Requires Windows Settings (UserChoice or multiple apps)  ·  unlocked rows apply directly",
                rect(34.0, 576.0, DA_WIDTH - 18.0, 598.0),
                rgb(0x686868),
            );

            // Confirmation modal (portable registration warning or conflict resolution)
            if let Some(ref kind) = self.confirm_modal {
                brush.SetColor(&rgba(0x000000, 0.68));
                rt.FillRectangle(&rect(0.0, 0.0, DA_WIDTH, DA_HEIGHT), &brush);
                let (box_r, cancel_r, confirm_r) = confirm_modal_rects();
                draw_box(&rt, &brush, box_r, 8.0, rgb(0x1A1A1A), rgb(0x4A4A4A), 1.5);
                let modal_content = match (kind, &self.reg_state) {
                    (ConfirmKind::RegisterPortableWarning, _) => Some((
                        "Register portable copy?",
                        "Register Portable",
                        rgb(0x007ACC),
                        "Registers as 'ArchiveHelper (Portable)' (separate from Installed).\nIf you move or delete this .exe without unregistering first, it stays\nin Windows' \"Open with\" list until cleaned up here.".to_string(),
                    )),
                    (
                        ConfirmKind::OverwriteToCurrent,
                        RegistrationState::ConflictOther {
                            current_exe,
                            registered_exe,
                            ..
                        },
                    ) => Some((
                        "Switch registration to this copy?",
                        "Switch copy",
                        rgb(0x007ACC),
                        format!(
                            "Updates '{}':\nFrom: {}\nTo:   {}",
                            current_identity().app_name,
                            shorten_path_middle(registered_exe, 48),
                            shorten_path_middle(current_exe, 48)
                        ),
                    )),
                    (
                        ConfirmKind::UnregisterOther,
                        RegistrationState::ConflictOther { registered_exe, .. },
                    ) => Some((
                        "Unregister another copy?",
                        "Unregister",
                        rgb(0xC9444B),
                        format!(
                            "Removes HKCU '{}' owned by:\n{}",
                            current_identity().app_name,
                            shorten_path_middle(registered_exe, 52)
                        ),
                    )),
                    _ => None,
                };
                if let Some((title, ok_label, ok_col, detail)) = modal_content {
                    draw_text(&rt, &brush, &self.fmt_title, title, rect(box_r.left + 16.0, box_r.top + 14.0, box_r.right - 16.0, box_r.top + 40.0), rgb(0xEEEEEE));
                    draw_text(&rt, &brush, &self.fmt_small, &detail, rect(box_r.left + 16.0, box_r.top + 46.0, box_r.right - 16.0, box_r.top + 114.0), rgb(0xCCCCCC));
                    draw_box(&rt, &brush, cancel_r, 5.0, if matches!(self.hover, DaHit::ConfirmCancel) { rgb(0x333333) } else { rgb(0x262626) }, rgb(0x444444), 1.0);
                    draw_text(&rt, &brush, &self.fmt_btn, "Cancel", cancel_r, rgb(0xCCCCCC));
                    draw_box(&rt, &brush, confirm_r, 5.0, ok_col, ok_col, 1.0);
                    draw_text(&rt, &brush, &self.fmt_btn, ok_label, confirm_r, rgb(0xFFFFFF));
                }
            }

            // Hidden managers hover dropdown (drawn last so it floats cleanly above the grid)
            if hidden_count > 0 && self.hidden_popup_alpha > 0.01 {
                let a = self.hidden_popup_alpha;
                let (pop_rect, items, all_rect) = self.hidden_popup_layout();
                for i in 1..=3 {
                    let sp = i as f32 * 2.5;
                    brush.SetColor(&rgba(0x000000, 0.18 * a));
                    rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect(pop_rect.left - sp * 0.4, pop_rect.top, pop_rect.right + sp * 0.4, pop_rect.bottom + sp), radiusX: 8.0 + sp, radiusY: 8.0 + sp }, &brush);
                }
                draw_box(&rt, &brush, pop_rect, 8.0, rgba(0x1E1E1E, a), rgba(0x3E3E3E, a), 1.5);
                for (id, r) in items {
                    let hov = matches!(&self.hover, DaHit::HiddenItem(h) if h == &id);
                    if hov {
                        brush.SetColor(&rgba(0x007ACC, 0.25 * a));
                        rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 5.0, radiusY: 5.0 }, &brush);
                    }
                    if let Some(mgr) = all_managers.iter().find(|m| m.id == id) {
                        if let Some(b) = icon_map.get(&mgr.id).and_then(|o| o.as_ref()) {
                            draw_bitmap_in_rect(&rt, b, rect(r.left + 8.0, r.top + 6.0, r.left + 26.0, r.top + 24.0), a);
                        }
                        draw_text(&rt, &brush, &self.fmt_small, &mgr.name, rect(r.left + 34.0, r.top, r.right - 8.0, r.bottom), rgba(0xEEEEEE, a));
                    }
                }
                brush.SetColor(&rgba(0x333333, a));
                rt.DrawLine(Vector2 { X: all_rect.left + 2.0, Y: all_rect.top - 2.0 }, Vector2 { X: all_rect.right - 2.0, Y: all_rect.top - 2.0 }, &brush, 1.0, None);
                let all_hov = matches!(self.hover, DaHit::BtnUnhideAll);
                draw_box(&rt, &brush, all_rect, 5.0, if all_hov { rgba(0x007ACC, 0.35 * a) } else { rgba(0x282828, a) }, rgba(0x3D3D3D, a), 1.0);
                draw_text(&rt, &brush, &self.fmt_btn, "Unhide all", all_rect, rgba(0xFFFFFF, a));
            }

            rt.SetTransform(&identity());
            chrome::draw_chrome(
                &rt,
                &brush,
                &self.fmt_chrome_title,
                ah_bmp.as_ref(),
                DA_WIDTH,
                DA_HEIGHT + chrome::TITLEBAR_HEIGHT,
                &self.chrome,
            );

            if rt.EndDraw(None, None).is_err() {
                self.rt = None;
                self.brush = None;
                self.icon_cache.clear();
            }
        }
    }

    fn icon_for(&mut self, rt: &ID2D1HwndRenderTarget, mgr: &ArchiveManager) -> Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap> {
        if mgr.is_ah {
            self.icon_cache.get_or_create_ah(rt, ICON_ICO)
        } else {
            self.icon_cache.get_or_create_exe(rt, &mgr.exe_path)
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_icon_radio(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        cx: f32,
        cy: f32,
        radius: f32,
        is_ah: bool,
        selected: bool,
        hovered: bool,
        bmp: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
        fallback_name: &str,
    ) {
        let (fill, border, border_w) = match (selected, hovered) {
            (true, _) if is_ah => (rgb(0x102A3F), rgb(0x007ACC), 2.2),
            (true, _) => (rgb(0x122D1B), rgb(0x28A745), 2.2),
            (false, true) => (rgb(0x2E2E2E), rgb(0x666666), 1.4),
            (false, false) => (rgb(0x232323), rgb(0x3A3A3A), 1.2),
        };
        let ell = D2D1_ELLIPSE {
            point: Vector2 { X: cx, Y: cy },
            radiusX: radius,
            radiusY: radius,
        };
        brush.SetColor(&fill);
        rt.FillEllipse(&ell, brush);
        brush.SetColor(&border);
        rt.DrawEllipse(&ell, brush, border_w, None);

        let icon_r = radius - 5.0;
        let icon_rect = rect(cx - icon_r, cy - icon_r, cx + icon_r, cy + icon_r);
        let opacity = if selected { 1.0 } else if hovered { 0.82 } else { 0.34 };
        if let Some(b) = bmp {
            draw_bitmap_in_rect(rt, b, icon_rect, opacity);
        } else {
            let letter = fallback_name.chars().next().unwrap_or('?').to_string();
            draw_text(rt, brush, &self.fmt_badge, &letter, icon_rect, rgba(0xFFFFFF, opacity));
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
}

unsafe extern "system" fn da_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(res) = chrome::handle_pre_init_nc_message(hwnd, msg, wparam, lparam) {
        if msg == WM_NCACTIVATE {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<DefaultAppsController>;
            if !ptr.is_null() {
                if let Ok(mut ctrl) = (*ptr).try_borrow_mut() {
                    ctrl.chrome.is_active = wparam.0 != 0;
                    ctrl.repaint();
                }
            }
        }
        return res;
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<DefaultAppsController>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let cell = &*ptr;

    match msg {
        WM_NCHITTEST => {
            if let Some(res) = chrome::handle_nchittest(hwnd, lparam, DA_WIDTH) {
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
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.paint();
            }
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        WM_SIZE => {
            if let Ok(ctrl) = cell.try_borrow() {
                if let Some(rt) = &ctrl.rt {
                    let mut rc = RECT::default();
                    if GetClientRect(hwnd, &mut rc).is_ok() {
                        let _ = rt.Resize(&D2D_SIZE_U {
                            width: (rc.right - rc.left).max(1) as u32,
                            height: (rc.bottom - rc.top).max(1) as u32,
                        });
                    }
                }
            }
            return LRESULT(0);
        }
        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) != 0;
            if let Ok(mut ctrl) = cell.try_borrow_mut() {
                ctrl.chrome.is_active = active;
                if active {
                    ctrl.refresh_system_state();
                }
                ctrl.repaint();
            }
            return LRESULT(0);
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u16 == 1 {
                if let Ok(ctrl) = cell.try_borrow() {
                    let is_ptr = ctrl.chrome.hover == ChromeHit::None
                        && !matches!(ctrl.hover, DaHit::None | DaHit::HiddenPopup);
                    let cur = if is_ptr { IDC_HAND } else { IDC_ARROW };
                    if let Ok(c) = LoadCursorW(None, cur) {
                        SetCursor(Some(c));
                    }
                    return LRESULT(1);
                }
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
            if ctrl.v_dragging {
                let y = raw_y - chrome::TITLEBAR_HEIGHT;
                let max_s = ctrl.max_scroll_y();
                if max_s > 0.0 {
                    let body = ctrl.grid_body_rect();
                    let thumb = ctrl.v_thumb_rect();
                    let thumb_h = thumb.bottom - thumb.top;
                    let track_h = (body.bottom - body.top - thumb_h).max(1.0);
                    let top = (y - ctrl.v_drag_offset - body.top).clamp(0.0, track_h);
                    ctrl.scroll_y = (top / track_h) * max_s;
                    ctrl.repaint();
                }
                return LRESULT(0);
            }
            if ctrl.h_dragging {
                let max_s = ctrl.max_scroll_x();
                if max_s > 0.0 {
                    let area = ctrl.mgr_area_rect();
                    let thumb = ctrl.h_thumb_rect();
                    let thumb_w = thumb.right - thumb.left;
                    let track_w = (area.right - area.left - thumb_w).max(1.0);
                    let left = (raw_x - ctrl.h_drag_offset - area.left).clamp(0.0, track_w);
                    ctrl.scroll_x = (left / track_w) * max_s;
                    ctrl.repaint();
                }
                return LRESULT(0);
            }
            let (consumed, chrome_changed) =
                ctrl.chrome.handle_mouse_move(hwnd, raw_x, raw_y, DA_WIDTH);
            if consumed || raw_y < chrome::TITLEBAR_HEIGHT {
                let inner_changed = ctrl.hover != DaHit::None;
                if inner_changed {
                    if matches!(ctrl.hover, DaHit::BtnHidden | DaHit::HiddenPopup | DaHit::HiddenItem(_) | DaHit::BtnUnhideAll) {
                        ctrl.schedule_hide_popup();
                    }
                    ctrl.hover = DaHit::None;
                }
                if chrome_changed || inner_changed {
                    ctrl.repaint();
                }
                return LRESULT(0);
            }
            let (x, y) = (raw_x, raw_y - chrome::TITLEBAR_HEIGHT);
            let next = ctrl.hit_test(x, y);
            let on_popup_area = matches!(next, DaHit::BtnHidden | DaHit::HiddenPopup | DaHit::HiddenItem(_) | DaHit::BtnUnhideAll);
            if on_popup_area {
                ctrl.show_hidden_popup();
            } else if matches!(ctrl.hover, DaHit::BtnHidden | DaHit::HiddenPopup | DaHit::HiddenItem(_) | DaHit::BtnUnhideAll) {
                ctrl.schedule_hide_popup();
            }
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
            if matches!(ctrl.hover, DaHit::BtnHidden | DaHit::HiddenPopup | DaHit::HiddenItem(_) | DaHit::BtnUnhideAll) {
                ctrl.schedule_hide_popup();
            }
            if ctrl.hover != DaHit::None {
                ctrl.hover = DaHit::None;
                repaint = true;
            }
            if repaint {
                ctrl.repaint();
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let pending = {
                let mut ctrl = cell.borrow_mut();
                let (raw_x, raw_y) = ctrl.dip(lparam);
                if ctrl.chrome.handle_lbutton_down(hwnd, raw_x, raw_y, DA_WIDTH)
                    || raw_y < chrome::TITLEBAR_HEIGHT
                {
                    return LRESULT(0);
                }
                let (x, y) = (raw_x, raw_y - chrome::TITLEBAR_HEIGHT);
                let hit = ctrl.hit_test(x, y);
                match hit {
                    DaHit::VScrollbar => {
                        let thumb = ctrl.v_thumb_rect();
                        ctrl.v_drag_offset = if pt_in_rect(&thumb, x, y) { y - thumb.top } else { (thumb.bottom - thumb.top) * 0.5 };
                        ctrl.v_dragging = true;
                        SetCapture(hwnd);
                        DaPendingAction::None
                    }
                    DaHit::HScrollbar => {
                        let thumb = ctrl.h_thumb_rect();
                        ctrl.h_drag_offset = if pt_in_rect(&thumb, x, y) { x - thumb.left } else { (thumb.right - thumb.left) * 0.5 };
                        ctrl.h_dragging = true;
                        SetCapture(hwnd);
                        DaPendingAction::None
                    }
                    other if other != DaHit::None => ctrl.handle_click(other),
                    _ => DaPendingAction::None,
                }
            };
            // Run Shell/registry actions outside the RefCell borrow because modal dialogs
            // (SHOpenWithDialog) and ShellExecuteW pump window messages re-entrantly.
            let outcome = match pending {
                DaPendingAction::None => None,
                DaPendingAction::Register => Some(match register_archive_helper_hkcu() {
                    Ok(()) => (
                        format!(
                            "Registered as '{}' in Windows Default Apps.",
                            current_identity().display_name
                        ),
                        false,
                    ),
                    Err(e) => (e, true),
                }),
                DaPendingAction::Unregister => Some(match unregister_archive_helper_hkcu() {
                    Ok(()) => (
                        format!(
                            "Unregistered '{}' from Windows HKCU.",
                            current_identity().display_name
                        ),
                        false,
                    ),
                    Err(e) => (e, true),
                }),
                DaPendingAction::ApplyAll(mgr) => Some(match apply_all_to_manager(&mgr) {
                    ApplyOutcome::Applied(msg) | ApplyOutcome::OpenedSystemUi(msg) => (msg, false),
                    ApplyOutcome::Failed(msg) => (msg, true),
                }),
                DaPendingAction::ApplyExt(ext, mgr) => Some(match apply_extension_default(ext, &mgr) {
                    ApplyOutcome::Applied(msg) | ApplyOutcome::OpenedSystemUi(msg) => (msg, false),
                    ApplyOutcome::Failed(msg) => (msg, true),
                }),
            };
            if let Some((msg, is_err)) = outcome {
                if ACTIVE_DA_HWND.load(Ordering::SeqCst) == hwnd.0 as isize {
                    let mut ctrl = cell.borrow_mut();
                    ctrl.set_status(msg, is_err);
                    ctrl.refresh_system_state();
                    ctrl.sync_anim_timer();
                    ctrl.repaint();
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let chrome_action = {
                let mut ctrl = cell.borrow_mut();
                let (raw_x, raw_y) = ctrl.dip(lparam);
                let (consumed, action) =
                    ctrl.chrome.handle_lbutton_up(hwnd, raw_x, raw_y, DA_WIDTH);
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
            let mut ctrl = cell.borrow_mut();
            if ctrl.v_dragging || ctrl.h_dragging {
                ctrl.v_dragging = false;
                ctrl.h_dragging = false;
                let _ = ReleaseCapture();
            }
            return LRESULT(0);
        }
        WM_MOUSEWHEEL => {
            let mut ctrl = cell.borrow_mut();
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
            let max_s = ctrl.max_scroll_y();
            if max_s > 0.0 {
                ctrl.scroll_y = (ctrl.scroll_y - delta * 42.0).clamp(0.0, max_s);
                ctrl.repaint();
            }
            return LRESULT(0);
        }
        WM_MOUSEHWHEEL => {
            let mut ctrl = cell.borrow_mut();
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
            let max_s = ctrl.max_scroll_x();
            if max_s > 0.0 {
                ctrl.scroll_x = (ctrl.scroll_x + delta * 48.0).clamp(0.0, max_s);
                ctrl.repaint();
            }
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            if wparam.0 == VK_ESCAPE.0 as usize {
                let mut ctrl = cell.borrow_mut();
                if ctrl.confirm_modal.is_some() {
                    ctrl.confirm_modal = None;
                    ctrl.repaint();
                } else {
                    drop(ctrl);
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
        }
        WM_TIMER => {
            let mut ctrl = cell.borrow_mut();
            match wparam.0 {
                TIMER_DA_ANIM => {
                    let now = Instant::now();
                    let dt = now.saturating_duration_since(ctrl.last_tick).as_secs_f32().clamp(0.001, 0.05);
                    ctrl.last_tick = now;
                    let step = dt / 0.14;
                    if ctrl.hidden_popup_open {
                        ctrl.hidden_popup_alpha = (ctrl.hidden_popup_alpha + step).min(1.0);
                    } else {
                        ctrl.hidden_popup_alpha = (ctrl.hidden_popup_alpha - step).max(0.0);
                    }
                    ctrl.sync_anim_timer();
                    ctrl.repaint();
                }
                TIMER_DA_POPUP_CLOSE => {
                    let _ = KillTimer(Some(hwnd), TIMER_DA_POPUP_CLOSE);
                    ctrl.hidden_popup_open = false;
                    ctrl.sync_anim_timer();
                    ctrl.repaint();
                }
                _ => {}
            }
            return LRESULT(0);
        }
        WM_DA_PICKED_EXE => {
            cell.borrow_mut().drain_events();
            return LRESULT(0);
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }
        WM_DESTROY => {
            ACTIVE_DA_HWND.store(0, Ordering::SeqCst);
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut RefCell<DefaultAppsController>;
            if !ptr.is_null() {
                let ctrl = Box::from_raw(ptr).into_inner();
                let _ = DeleteObject(ctrl.bg_brush.into());
                if let Some(ic) = ctrl.icon_small {
                    let _ = DestroyIcon(ic);
                }
                if let Some(ic) = ctrl.icon_big {
                    let _ = DestroyIcon(ic);
                }
            }
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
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
