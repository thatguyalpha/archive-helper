use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1HwndRenderTarget, ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_ALIASED,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteTextFormat, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR,
    DWMWA_COLOR_NONE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ScreenToClient, MONITORINFO,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetCursorPos, PostMessageW, SendMessageW, SetWindowPos, ShowWindow, HICON,
    HTCAPTION, HTCLIENT, ICON_BIG, ICON_SMALL, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SW_MINIMIZE, WINDOW_STYLE as WIN_WINDOW_STYLE, WM_CLOSE,
    WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCPAINT, WM_SETICON, WS_EX_APPWINDOW, WS_EX_TOPMOST,
    WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
};
use windows_core::{w, PCWSTR};
use windows_numerics::{Matrix3x2, Vector2};

pub const TITLEBAR_HEIGHT: f32 = 34.0;
pub const CAPTION_BTN_WIDTH: f32 = 46.0;
pub const BG_COLOR: u32 = 0x161616;
pub const BORDER_COLOR: u32 = 0x2E2E2E;

/// Shared window style for all custom-chrome top-level windows.
/// Uses `WS_POPUP` instead of `WS_OVERLAPPED | WS_CAPTION` so Windows 11 never invokes
/// its legacy Aero Basic non-client frame painter during focus changes or drag loops.
pub const WINDOW_STYLE: WIN_WINDOW_STYLE =
    WIN_WINDOW_STYLE(WS_POPUP.0 | WS_MINIMIZEBOX.0 | WS_SYSMENU.0);

const TITLE_COLOR_ACTIVE: u32 = 0xD8D8D8;
const TITLE_COLOR_INACTIVE: u32 = 0x8A8A8A;
const GLYPH_COLOR_ACTIVE: u32 = 0xCFCFCF;
const GLYPH_COLOR_INACTIVE: u32 = 0x7A7A7A;
const CLOSE_HOVER_BG: u32 = 0xC42B1C;
const CLOSE_PRESS_BG: u32 = 0xA32417;

pub struct ChromeWindowSpec {
    pub class_name: PCWSTR,
    pub title: PCWSTR,
    pub hinstance: HINSTANCE,
    pub always_on_top: bool,
    pub client_width: f32,
    pub client_height: f32,
    pub center_on_cursor: bool,
}

pub struct ChromeWindow {
    pub hwnd: HWND,
    pub rounded_corners: bool,
}

/// Creates a top-level custom-chrome window using the shared style, monitor centering,
/// and DWM frame configuration.
pub unsafe fn create_chrome_window(spec: ChromeWindowSpec) -> windows_core::Result<ChromeWindow> {
    let sys_dpi = GetDpiForSystem();
    let scale = if sys_dpi > 0 {
        sys_dpi as f32 / 96.0
    } else {
        1.0
    };
    let win_w = (spec.client_width * scale).round() as i32;
    let win_h = ((spec.client_height + TITLEBAR_HEIGHT) * scale).round() as i32;
    let ex_style = if spec.always_on_top {
        WS_EX_APPWINDOW | WS_EX_TOPMOST
    } else {
        WS_EX_APPWINDOW
    };

    let mut anchor = POINT { x: 0, y: 0 };
    if spec.center_on_cursor {
        let _ = GetCursorPos(&mut anchor);
    }
    let monitor = MonitorFromPoint(anchor, MONITOR_DEFAULTTOPRIMARY);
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
        // WS_POPUP treats CW_USEDEFAULT as a literal coordinate, so fall back to (0, 0).
        (0, 0)
    };

    let hwnd = CreateWindowExW(
        ex_style,
        spec.class_name,
        spec.title,
        WINDOW_STYLE,
        x,
        y,
        win_w,
        win_h,
        None,
        None,
        Some(spec.hinstance),
        None,
    )?;

    let rounded_corners = apply_window_frame(hwnd);
    Ok(ChromeWindow {
        hwnd,
        rounded_corners,
    })
}

pub unsafe fn apply_icons(hwnd: HWND, icon_small: Option<HICON>, icon_big: Option<HICON>) {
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChromeHit {
    None,
    Minimize,
    Close,
}

pub struct ChromeState {
    pub hover: ChromeHit,
    pub active: ChromeHit,
    pub is_active: bool,
    pub rounded_corners: bool,
    pub title: String,
    pub tracking_leave: bool,
}

impl ChromeState {
    pub fn new(title: impl Into<String>, rounded_corners: bool) -> Self {
        Self {
            hover: ChromeHit::None,
            active: ChromeHit::None,
            is_active: true,
            rounded_corners,
            title: title.into(),
            tracking_leave: false,
        }
    }

    pub fn hit_test(raw_x: f32, raw_y: f32, win_w: f32) -> ChromeHit {
        if raw_y < 0.0 || raw_y >= TITLEBAR_HEIGHT || raw_x < 0.0 || raw_x >= win_w {
            return ChromeHit::None;
        }
        if raw_x >= win_w - CAPTION_BTN_WIDTH {
            ChromeHit::Close
        } else if raw_x >= win_w - CAPTION_BTN_WIDTH * 2.0 {
            ChromeHit::Minimize
        } else {
            ChromeHit::None
        }
    }

    pub fn handle_mouse_move(
        &mut self,
        hwnd: HWND,
        raw_x: f32,
        raw_y: f32,
        win_w: f32,
    ) -> (bool, bool) {
        let hit = Self::hit_test(raw_x, raw_y, win_w);
        if hit != ChromeHit::None || self.active != ChromeHit::None {
            if !self.tracking_leave {
                unsafe {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
                self.tracking_leave = true;
            }
            let changed = self.hover != hit;
            self.hover = hit;
            return (true, changed);
        }
        let changed = self.hover != ChromeHit::None;
        self.hover = ChromeHit::None;
        (false, changed)
    }

    pub fn handle_mouse_leave(&mut self) -> bool {
        self.tracking_leave = false;
        let changed = self.hover != ChromeHit::None;
        self.hover = ChromeHit::None;
        changed
    }

    pub fn handle_nc_mouse_move(&mut self) -> bool {
        let changed = self.hover != ChromeHit::None;
        self.hover = ChromeHit::None;
        changed
    }

    pub fn handle_lbutton_down(
        &mut self,
        hwnd: HWND,
        raw_x: f32,
        raw_y: f32,
        win_w: f32,
    ) -> bool {
        let hit = Self::hit_test(raw_x, raw_y, win_w);
        if hit == ChromeHit::None {
            return false;
        }
        self.active = hit;
        self.hover = hit;
        unsafe {
            SetCapture(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        true
    }

    pub fn handle_lbutton_up(
        &mut self,
        hwnd: HWND,
        raw_x: f32,
        raw_y: f32,
        win_w: f32,
    ) -> (bool, Option<ChromeHit>) {
        if self.active == ChromeHit::None {
            return (false, None);
        }
        let pressed = self.active;
        self.active = ChromeHit::None;
        unsafe {
            let _ = ReleaseCapture();
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        let hit = Self::hit_test(raw_x, raw_y, win_w);
        let fired = if hit == pressed { Some(pressed) } else { None };
        (true, fired)
    }

    pub fn handle_capture_changed(&mut self) -> bool {
        let changed = self.active != ChromeHit::None;
        self.active = ChromeHit::None;
        changed
    }
}

pub fn execute_action(hwnd: HWND, hit: ChromeHit) {
    unsafe {
        match hit {
            ChromeHit::Minimize => {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
            ChromeHit::Close => {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            ChromeHit::None => {}
        }
    }
}

/// Handles non-client frame messages (including those arriving before `GWLP_USERDATA` is attached).
pub unsafe fn handle_pre_init_nc_message(
    _hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    _lparam: LPARAM,
) -> Option<LRESULT> {
    const WM_NCUAHDRAWCAPTION: u32 = 0x00AE;
    const WM_NCUAHDRAWFRAME: u32 = 0x00AF;
    match msg {
        WM_NCCALCSIZE if wparam.0 != 0 => Some(LRESULT(0)),
        WM_NCPAINT => Some(LRESULT(0)),
        WM_NCUAHDRAWCAPTION | WM_NCUAHDRAWFRAME => Some(LRESULT(0)),
        WM_NCACTIVATE => Some(LRESULT(1)),
        _ => None,
    }
}

pub unsafe fn handle_nchittest(hwnd: HWND, lparam: LPARAM, win_w: f32) -> Option<LRESULT> {
    let sx = (lparam.0 & 0xFFFF) as i16 as i32;
    let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    let mut pt = POINT { x: sx, y: sy };
    if !ScreenToClient(hwnd, &mut pt).as_bool() {
        return None;
    }
    let dpi = GetDpiForWindow(hwnd);
    let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
    let dx = pt.x as f32 / scale;
    let dy = pt.y as f32 / scale;
    if dy >= 0.0 && dy < TITLEBAR_HEIGHT && dx >= 0.0 && dx < win_w {
        if dx >= win_w - CAPTION_BTN_WIDTH * 2.0 {
            Some(LRESULT(HTCLIENT as isize))
        } else {
            Some(LRESULT(HTCAPTION as isize))
        }
    } else {
        None
    }
}

/// Configures DWM for a frameless dark window with native Windows 11 rounded corners and shadow.
/// Returns `true` when Windows accepted `DWMWCP_ROUND` (Windows 11+).
pub unsafe fn apply_window_frame(hwnd: HWND) -> bool {
    let dark: i32 = 1;
    let cap: u32 = 0x00161616;
    let round: i32 = DWMWCP_ROUND.0;
    let border_none: u32 = DWMWA_COLOR_NONE;

    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        &dark as *const _ as _,
        std::mem::size_of::<i32>() as u32,
    );
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_CAPTION_COLOR,
        &cap as *const _ as _,
        std::mem::size_of::<u32>() as u32,
    );
    let rounded_corners = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &round as *const _ as _,
        std::mem::size_of::<i32>() as u32,
    )
    .is_ok();
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_BORDER_COLOR,
        &border_none as *const _ as _,
        std::mem::size_of::<u32>() as u32,
    );

    let margins = MARGINS {
        cxLeftWidth: 0,
        cxRightWidth: 0,
        cyTopHeight: 0,
        cyBottomHeight: 1,
    };
    let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

    let _ = SetWindowPos(
        hwnd,
        None,
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
    );

    rounded_corners
}

pub fn client_transform() -> Matrix3x2 {
    Matrix3x2 {
        M11: 1.0,
        M12: 0.0,
        M21: 0.0,
        M22: 1.0,
        M31: 0.0,
        M32: TITLEBAR_HEIGHT,
    }
}

pub fn create_title_format(dwrite: &IDWriteFactory) -> windows_core::Result<IDWriteTextFormat> {
    unsafe {
        let fmt = dwrite.CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            12.0,
            w!("en-US"),
        )?;
        let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
        let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        if let Ok(ellipsis) = dwrite.CreateEllipsisTrimmingSign(&fmt) {
            let trimming = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            let _ = fmt.SetTrimming(&trimming, Some(&ellipsis));
        }
        Ok(fmt)
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn draw_chrome(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    title_fmt: &IDWriteTextFormat,
    app_icon: Option<&ID2D1Bitmap>,
    win_w: f32,
    win_h: f32,
    state: &ChromeState,
) {
    // Solid titlebar background prevents inner content from bleeding above y=TITLEBAR_HEIGHT.
    brush.SetColor(&rgb(BG_COLOR));
    rt.FillRectangle(
        &D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: win_w,
            bottom: TITLEBAR_HEIGHT,
        },
        brush,
    );

    // App icon (16x16 DIPs, vertically centered)
    if let Some(icon) = app_icon {
        let icon_sz = 16.0;
        let icon_y = (TITLEBAR_HEIGHT - icon_sz) * 0.5;
        let dst = D2D_RECT_F {
            left: 11.0,
            top: icon_y,
            right: 11.0 + icon_sz,
            bottom: icon_y + icon_sz,
        };
        let alpha = if state.is_active { 1.0 } else { 0.65 };
        rt.DrawBitmap(
            icon,
            Some(&dst),
            alpha,
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            None,
        );
    }

    // Window title
    let title_col = if state.is_active {
        TITLE_COLOR_ACTIVE
    } else {
        TITLE_COLOR_INACTIVE
    };
    let title_rect = D2D_RECT_F {
        left: 35.0,
        top: 0.0,
        right: (win_w - CAPTION_BTN_WIDTH * 2.0 - 8.0).max(35.0),
        bottom: TITLEBAR_HEIGHT,
    };
    let wide: Vec<u16> = state.title.encode_utf16().collect();
    brush.SetColor(&rgb(title_col));
    rt.DrawText(
        &wide,
        title_fmt,
        &title_rect,
        brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
    );

    // Minimize button
    let min_left = win_w - CAPTION_BTN_WIDTH * 2.0;
    let min_right = win_w - CAPTION_BTN_WIDTH;
    let min_rect = D2D_RECT_F {
        left: min_left,
        top: 1.0,
        right: min_right,
        bottom: TITLEBAR_HEIGHT,
    };
    let min_hovered = state.hover == ChromeHit::Minimize;
    let min_pressed = state.active == ChromeHit::Minimize && min_hovered;
    if min_pressed {
        brush.SetColor(&rgba(0xFFFFFF, 0.22));
        rt.FillRectangle(&min_rect, brush);
    } else if min_hovered {
        brush.SetColor(&rgba(0xFFFFFF, 40.0 / 255.0));
        rt.FillRectangle(&min_rect, brush);
    }
    let min_fg = if min_hovered || min_pressed {
        0xFFFFFF
    } else if state.is_active {
        GLYPH_COLOR_ACTIVE
    } else {
        GLYPH_COLOR_INACTIVE
    };
    let min_cx = (min_left + min_right) * 0.5;
    let min_cy = (TITLEBAR_HEIGHT * 0.5).floor() + 0.5;
    rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
    brush.SetColor(&rgb(min_fg));
    rt.DrawLine(
        Vector2 {
            X: min_cx - 5.0,
            Y: min_cy,
        },
        Vector2 {
            X: min_cx + 5.0,
            Y: min_cy,
        },
        brush,
        1.0,
        None,
    );
    rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

    // Close button
    let close_left = min_right;
    let close_right = win_w;
    let close_hovered = state.hover == ChromeHit::Close;
    let close_pressed = state.active == ChromeHit::Close && close_hovered;
    if close_pressed || close_hovered {
        brush.SetColor(&rgb(if close_pressed {
            CLOSE_PRESS_BG
        } else {
            CLOSE_HOVER_BG
        }));
        if state.rounded_corners {
            // Keep the hover fill strictly inside the rounded top-right border stroke.
            let right_in = close_right - 1.0;
            let top_in = 1.0;
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: close_left,
                        top: top_in,
                        right: right_in,
                        bottom: TITLEBAR_HEIGHT,
                    },
                    radiusX: 7.0,
                    radiusY: 7.0,
                },
                brush,
            );
            rt.FillRectangle(
                &D2D_RECT_F {
                    left: close_left,
                    top: top_in,
                    right: close_left + 10.0,
                    bottom: TITLEBAR_HEIGHT,
                },
                brush,
            );
            rt.FillRectangle(
                &D2D_RECT_F {
                    left: close_left,
                    top: top_in + 9.0,
                    right: right_in,
                    bottom: TITLEBAR_HEIGHT,
                },
                brush,
            );
        } else {
            rt.FillRectangle(
                &D2D_RECT_F {
                    left: close_left,
                    top: 1.0,
                    right: close_right - 1.0,
                    bottom: TITLEBAR_HEIGHT,
                },
                brush,
            );
        }
    }
    let close_fg = if close_hovered || close_pressed {
        0xFFFFFF
    } else if state.is_active {
        GLYPH_COLOR_ACTIVE
    } else {
        GLYPH_COLOR_INACTIVE
    };
    let close_cx = (close_left + close_right) * 0.5;
    let close_cy = TITLEBAR_HEIGHT * 0.5;
    brush.SetColor(&rgb(close_fg));
    rt.DrawLine(
        Vector2 {
            X: close_cx - 4.75,
            Y: close_cy - 4.75,
        },
        Vector2 {
            X: close_cx + 4.75,
            Y: close_cy + 4.75,
        },
        brush,
        1.1,
        None,
    );
    rt.DrawLine(
        Vector2 {
            X: close_cx + 4.75,
            Y: close_cy - 4.75,
        },
        Vector2 {
            X: close_cx - 4.75,
            Y: close_cy + 4.75,
        },
        brush,
        1.1,
        None,
    );

    // Outer 1px border drawn last so hover fills sit cleanly inside the border line.
    brush.SetColor(&rgb(BORDER_COLOR));
    let border_rect = D2D_RECT_F {
        left: 0.5,
        top: 0.5,
        right: win_w - 0.5,
        bottom: win_h - 0.5,
    };
    if state.rounded_corners {
        rt.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: border_rect,
                radiusX: 7.5,
                radiusY: 7.5,
            },
            brush,
            1.0,
            None,
        );
    } else {
        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
        rt.DrawRectangle(&border_rect, brush, 1.0, None);
        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    }
}

const fn rgb(hex: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xFF) as f32 / 255.0,
        g: ((hex >> 8) & 0xFF) as f32 / 255.0,
        b: (hex & 0xFF) as f32 / 255.0,
        a: 1.0,
    }
}

const fn rgba(hex: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xFF) as f32 / 255.0,
        g: ((hex >> 8) & 0xFF) as f32 / 255.0,
        b: (hex & 0xFF) as f32 / 255.0,
        a,
    }
}
