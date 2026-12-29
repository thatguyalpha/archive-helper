use std::f32::consts::PI;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN,
    D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1PathGeometry,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT,
    D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINE_JOIN_ROUND,
    D2D1_PRESENT_OPTIONS_IMMEDIATELY, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_SWEEP_DIRECTION_CLOCKWISE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_EXTRA_BOLD, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows_core::{w, BOOL, HSTRING, Result};
use windows_numerics::{Matrix3x2, Vector2};

use crate::chrome::{self, ChromeState};
use crate::svg_path::build_svg_path_geometry;

pub const WIN_WIDTH: f32 = 340.0;
pub const WIN_HEIGHT: f32 = 264.0;
pub const DONE_UNLOCK_SECS: f32 = 2.2;

const ICON_ICO: &[u8] = include_bytes!("../../archive-helper-gui/icons/icon.ico");
const FOLDER_SVG: &str = "M 40,130 L 40,400 A 30,30 0 0 0 70,430 L 445,430 A 30,30 0 0 0 475,400 L 475,157 A 30,30 0 0 0 445,127 L 290,127 C 265,127 240,82 212,82 L 70,82 A 30,30 0 0 0 40,112 Z M 189,260 A 63,63 0 1 0 315,260 A 63,63 0 1 0 189,260 Z M 308,316 L 354,362";
const CHECKBOX_CHECK_SVG: &str = "M 2.5,7.5 L 6,11 L 13.5,3.5";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Setup,
    Installing,
    Installed,
    UninstallConfirm,
    Uninstalling,
    Uninstalled,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitTarget {
    None,
    PathRow,
    BtnInstall,
    BtnDefaultApps,
    BtnDoneClose,
    BtnDoneOpen,
    ChkDeleteSettings,
    BtnUninstallCancel,
    BtnUninstallConfirm,
    BtnUninstalledClose,
    BtnErrorClose,
}

pub struct UiState {
    pub screen: Screen,
    pub version: String,
    pub display_path: String,
    pub delete_settings: bool,
    pub error_title: String,
    pub error_message: String,

    pub hover: HitTarget,
    pub active: HitTarget,

    pub target_ratio: f32,
    pub anim_ratio: f32,
    pub bytes_done: u64,
    pub bytes_total: u64,

    pub badge_alpha: f32,
    pub badge_scale: f32,
    pub badge_elapsed: f32,
    pub check_reveal: f32,
    pub icon_alpha: f32,
    pub icon_scale: f32,
    pub ring_y: f32,
    pub ring_start_y: f32,
    pub ring_target_y: f32,
    pub ring_tween_elapsed: f32,
    pub unlock_elapsed: f32,

    pub path_rect: D2D_RECT_F,
    pub chk_rect: D2D_RECT_F,
    pub chk_box_rect: D2D_RECT_F,
}

pub const BTN_INSTALL_RECT: D2D_RECT_F = rect(22.0, 204.0, 318.0, 244.0);
pub const BTN_DEFAULT_APPS_RECT: D2D_RECT_F = rect(22.0, 174.0, 318.0, 208.0);
pub const BTN_DONE_CLOSE_RECT: D2D_RECT_F = rect(22.0, 216.0, 142.0, 250.0);
pub const BTN_DONE_OPEN_RECT: D2D_RECT_F = rect(150.0, 216.0, 318.0, 250.0);
pub const BTN_UNINST_CANCEL_RECT: D2D_RECT_F = rect(22.0, 202.0, 142.0, 240.0);
pub const BTN_UNINST_CONFIRM_RECT: D2D_RECT_F = rect(150.0, 202.0, 318.0, 240.0);
pub const BTN_UNINST_CLOSE_RECT: D2D_RECT_F = rect(22.0, 198.0, 318.0, 236.0);
pub const BTN_ERROR_CLOSE_RECT: D2D_RECT_F = rect(22.0, 202.0, 318.0, 240.0);

pub const fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

pub fn pt_in_rect(r: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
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

fn lerp_color(a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    let t = t.clamp(0.0, 1.0);
    D2D1_COLOR_F {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

pub fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

pub fn ease_out_back(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let c1 = 1.70158_f32;
    let c3 = c1 + 1.0;
    1.0 + c3 * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)
}

fn identity_matrix() -> Matrix3x2 {
    Matrix3x2 {
        M11: 1.0,
        M12: 0.0,
        M21: 0.0,
        M22: 1.0,
        M31: 0.0,
        M32: 0.0,
    }
}

fn viewbox_matrix(vb_x: f32, vb_y: f32, vb_w: f32, vb_h: f32, target: D2D_RECT_F) -> Matrix3x2 {
    let tw = target.right - target.left;
    let th = target.bottom - target.top;
    let scale = (tw / vb_w).min(th / vb_h);
    let tx = target.left + (tw - vb_w * scale) * 0.5 - vb_x * scale;
    let ty = target.top + (th - vb_h * scale) * 0.5 - vb_y * scale;
    Matrix3x2 {
        M11: scale,
        M12: 0.0,
        M21: 0.0,
        M22: scale,
        M31: tx,
        M32: ty,
    }
}

pub struct Renderer {
    hwnd: HWND,
    d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    rt: Option<ID2D1HwndRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    app_icon: Option<ID2D1Bitmap>,

    round_stroke: ID2D1StrokeStyle,
    geom_folder: ID2D1PathGeometry,
    geom_checkbox_check: ID2D1PathGeometry,

    fmt_title: IDWriteTextFormat,
    fmt_title_center: IDWriteTextFormat,
    fmt_version: IDWriteTextFormat,
    fmt_path: IDWriteTextFormat,
    fmt_sub: IDWriteTextFormat,
    fmt_sub_wrap: IDWriteTextFormat,
    fmt_bang: IDWriteTextFormat,
    fmt_btn_lg: IDWriteTextFormat,
    fmt_btn: IDWriteTextFormat,
    fmt_chk: IDWriteTextFormat,
    fmt_chrome_title: IDWriteTextFormat,
}

impl Renderer {
    pub fn new(hwnd: HWND) -> Result<Self> {
        unsafe {
            let d2d_factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite_factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let round_stroke = d2d_factory.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    ..Default::default()
                },
                None,
            )?;

            let ui_family = resolve_ui_font_family(&dwrite_factory);
            let mono_family = HSTRING::from("Consolas");

            let fmt_title = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                16.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_title_center = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                16.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_version = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_NORMAL,
                12.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_path = make_text_format(
                &dwrite_factory,
                &mono_family,
                DWRITE_FONT_WEIGHT_NORMAL,
                11.5,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let ellipsis = dwrite_factory.CreateEllipsisTrimmingSign(&fmt_path)?;
            fmt_path.SetTrimming(
                &DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                },
                &ellipsis,
            )?;
            fmt_path.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;

            let fmt_sub = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_NORMAL,
                12.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_sub_wrap = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_NORMAL,
                11.5,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            )?;
            fmt_sub_wrap.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;

            let fmt_bang = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_EXTRA_BOLD,
                12.5,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_btn_lg = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                15.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_btn = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_MEDIUM,
                12.5,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_chk = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_NORMAL,
                12.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;

            let fmt_chrome_title = chrome::create_title_format(&dwrite_factory)?;

            let mut renderer = Self {
                hwnd,
                geom_folder: build_svg_path_geometry(&d2d_factory, FOLDER_SVG)?,
                geom_checkbox_check: build_svg_path_geometry(&d2d_factory, CHECKBOX_CHECK_SVG)?,
                d2d_factory,
                dwrite_factory,
                rt: None,
                brush: None,
                app_icon: None,
                round_stroke,
                fmt_title,
                fmt_title_center,
                fmt_version,
                fmt_path,
                fmt_sub,
                fmt_sub_wrap,
                fmt_bang,
                fmt_btn_lg,
                fmt_btn,
                fmt_chk,
                fmt_chrome_title,
            };
            renderer.ensure_render_target()?;
            Ok(renderer)
        }
    }

    pub fn ensure_render_target(&mut self) -> Result<()> {
        if self.rt.is_some() {
            return Ok(());
        }
        unsafe {
            let mut rc = Default::default();
            GetClientRect(self.hwnd, &mut rc)?;
            let width = (rc.right - rc.left).max(1) as u32;
            let height = (rc.bottom - rc.top).max(1) as u32;
            let dpi = GetDpiForWindow(self.hwnd);
            let dpi_f = if dpi > 0 { dpi as f32 } else { 96.0 };

            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                // Hardware-accelerated with automatic software fallback; DwmFlush paces frames
                // at the monitor's native refresh rate (60 / 120 / 240+ Hz).
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: dpi_f,
                dpiY: dpi_f,
                ..Default::default()
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U { width, height },
                presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
            };
            let rt = self
                .d2d_factory
                .CreateHwndRenderTarget(&rt_props, &hwnd_props)?;
            let brush = rt.CreateSolidColorBrush(&rgb(0xFFFFFF), None)?;
            self.app_icon = load_app_icon_bitmap(&rt, ICON_ICO);
            self.rt = Some(rt);
            self.brush = Some(brush);
        }
        Ok(())
    }

    pub fn resize(&mut self) {
        if let Some(rt) = &self.rt {
            unsafe {
                let mut rc = Default::default();
                if GetClientRect(self.hwnd, &mut rc).is_ok() {
                    let size = D2D_SIZE_U {
                        width: (rc.right - rc.left).max(1) as u32,
                        height: (rc.bottom - rc.top).max(1) as u32,
                    };
                    let _ = rt.Resize(&size);
                }
            }
        }
    }

    pub fn update_dynamic_hit_rects(&self, state: &mut UiState) {
        let max_path_w = WIN_WIDTH - 48.0;
        let tw = self.measure_text_width(&self.fmt_path, &state.display_path);
        let content_w = (13.0 + 6.0 + tw).min(max_path_w);
        let px = (WIN_WIDTH - content_w) * 0.5;
        state.path_rect = rect(px - 7.0, 156.0, px + content_w + 7.0, 182.0);

        let chk_label = "delete settings & passwords";
        let cw = self.measure_text_width(&self.fmt_chk, chk_label);
        let total_cw = 14.0 + 6.0 + cw;
        let cx = ((WIN_WIDTH - total_cw) * 0.5).round();
        state.chk_box_rect = rect(cx, 169.0, cx + 14.0, 183.0);
        state.chk_rect = rect(cx - 2.0, 166.0, cx + total_cw + 2.0, 186.0);
    }

    fn measure_text_width(&self, fmt: &IDWriteTextFormat, text: &str) -> f32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self
                .dwrite_factory
                .CreateTextLayout(&wide, fmt, 1000.0, 100.0)
            else {
                return 0.0;
            };
            let mut metrics = Default::default();
            if layout.GetMetrics(&mut metrics).is_ok() {
                metrics.widthIncludingTrailingWhitespace
            } else {
                0.0
            }
        }
    }

    pub fn paint(&mut self, state: &mut UiState, chrome_state: &ChromeState) {
        if self.ensure_render_target().is_err() {
            return;
        }
        self.update_dynamic_hit_rects(state);

        let Some(rt) = self.rt.clone() else { return };
        let Some(brush) = self.brush.clone() else { return };

        unsafe {
            rt.BeginDraw();
            rt.SetTransform(&identity_matrix());
            rt.Clear(Some(&rgb(0x161616)));
            rt.SetTransform(&chrome::client_transform());

            let rcx = WIN_WIDTH * 0.5;
            let rcy = state.ring_y;

            self.draw_ring_centerpiece(&rt, &brush, state, rcx, rcy);

            match state.screen {
                Screen::Setup => self.draw_setup(&rt, &brush, state),
                Screen::Installing => self.draw_installing(&rt, &brush, state),
                Screen::Installed => self.draw_installed(&rt, &brush, state),
                Screen::UninstallConfirm => self.draw_uninstall_confirm(&rt, &brush, state),
                Screen::Uninstalling => self.draw_uninstalling(&rt, &brush, state),
                Screen::Uninstalled => self.draw_uninstalled(&rt, &brush, state),
                Screen::Error => self.draw_error(&rt, &brush, state),
            }

            rt.SetTransform(&identity_matrix());
            chrome::draw_chrome(
                &rt,
                &brush,
                &self.fmt_chrome_title,
                self.app_icon.as_ref(),
                WIN_WIDTH,
                WIN_HEIGHT + chrome::TITLEBAR_HEIGHT,
                chrome_state,
            );

            if rt.EndDraw(None, None).is_err() {
                self.rt = None;
                self.brush = None;
                self.app_icon = None;
            }
        }
    }

    unsafe fn draw_ring_centerpiece(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
        cx: f32,
        cy: f32,
    ) {
        let r = 38.0;
        let sw = 4.5;

        // Track ring (Direct2D strokes centered on r — exact 0.00px alignment with arc!)
        brush.SetColor(&rgb(0x262626));
        rt.DrawEllipse(
            &D2D1_ELLIPSE {
                point: Vector2 { X: cx, Y: cy },
                radiusX: r,
                radiusY: r,
            },
            brush,
            sw,
            None,
        );

        // App icon centered inside ring (Option 1: 52x52 inside r=38)
        if state.icon_alpha > 0.01 {
            if let Some(bmp) = &self.app_icon {
                let sz = 52.0 * state.icon_scale;
                let dst = rect(cx - sz * 0.5, cy - sz * 0.5, cx + sz * 0.5, cy + sz * 0.5);
                rt.DrawBitmap(
                    bmp,
                    Some(&dst),
                    state.icon_alpha.clamp(0.0, 1.0),
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
        }

        // Outer progress / state ring arc
        match state.screen {
            Screen::Installing => {
                self.draw_progress_arc(rt, brush, cx, cy, r, sw, state.anim_ratio, rgb(0x007ACC));
            }
            Screen::Installed => {
                let arc_a = (1.0 - state.badge_alpha).clamp(0.0, 1.0);
                if arc_a > 0.01 {
                    self.draw_progress_arc(
                        rt,
                        brush,
                        cx,
                        cy,
                        r,
                        sw,
                        1.0,
                        rgba(0x007ACC, arc_a),
                    );
                }
            }
            Screen::UninstallConfirm | Screen::Error => {
                self.draw_progress_arc(rt, brush, cx, cy, r, sw, 1.0, rgb(0xDC3545));
            }
            Screen::Uninstalling => {
                self.draw_progress_arc(rt, brush, cx, cy, r, sw, state.anim_ratio, rgb(0xDC3545));
            }
            Screen::Uninstalled => {
                let arc_a = (1.0 - state.badge_alpha).clamp(0.0, 1.0);
                if arc_a > 0.01 {
                    self.draw_progress_arc(
                        rt,
                        brush,
                        cx,
                        cy,
                        r,
                        sw,
                        1.0,
                        rgba(0xDC3545, arc_a),
                    );
                }
            }
            Screen::Setup => {}
        }

        // Done green badge (r=31) + smooth ease_in_out_cubic stroke-revealed checkmark
        if state.badge_alpha > 0.01 {
            let br = 31.0 * state.badge_scale;
            brush.SetColor(&rgba(0x28A745, state.badge_alpha));
            rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { X: cx, Y: cy },
                    radiusX: br,
                    radiusY: br,
                },
                brush,
            );
            if state.check_reveal > 0.002 {
                self.draw_check_reveal(
                    rt,
                    brush,
                    cx,
                    cy,
                    2.55 * state.badge_scale,
                    state.check_reveal,
                    rgba(0xFFFFFF, state.badge_alpha),
                );
            }
        }
    }

    unsafe fn draw_title_with_version(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        y_top: f32,
        y_bot: f32,
        version: &str,
    ) {
        let title = "Archive Helper";
        let ver = format!("v{version}");
        let tw = self.measure_text_width(&self.fmt_title, title);
        let vw = self.measure_text_width(&self.fmt_version, &ver);
        let gap = 7.0;
        let total = tw + gap + vw;
        let sx = (WIN_WIDTH - total) * 0.5;
        draw_text_rect(
            rt,
            brush,
            &self.fmt_title,
            title,
            rect(sx, y_top, sx + tw + 4.0, y_bot),
            rgb(0xEEEEEE),
        );
        draw_text_rect(
            rt,
            brush,
            &self.fmt_version,
            &ver,
            rect(sx + tw + gap, y_top + 1.0, sx + total + 4.0, y_bot + 1.0),
            rgb(0x777777),
        );
    }

    unsafe fn draw_setup(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        self.draw_title_with_version(rt, brush, 126.0, 150.0, &state.version);

        // Clickable path row (folder icon + %LOCALAPPDATA%\ArchiveHelper)
        let path_hov = state.hover == HitTarget::PathRow;
        if path_hov {
            draw_rounded_box(rt, brush, state.path_rect, 5.0, rgb(0x202020), rgb(0x2E2E2E), 1.0);
        }
        let icon_fg = if path_hov { rgb(0xEEEEEE) } else { rgb(0x9E9E9E) };
        let text_fg = if path_hov { rgb(0xEEEEEE) } else { rgb(0x9E9E9E) };
        let inner_left = state.path_rect.left + 7.0;
        let icon_box = rect(inner_left, 162.5, inner_left + 13.0, 175.5);
        self.draw_svg_stroke(
            rt,
            brush,
            &self.geom_folder,
            (15.0, 57.0, 485.0, 398.0),
            icon_box,
            icon_fg,
            40.0,
        );
        draw_text_rect(
            rt,
            brush,
            &self.fmt_path,
            &state.display_path,
            rect(inner_left + 19.0, 156.0, state.path_rect.right - 7.0, 182.0),
            text_fg,
        );

        // Full-width primary "install" button (40px tall, 15px bold)
        let hov = state.hover == HitTarget::BtnInstall;
        let pressed = state.active == HitTarget::BtnInstall;
        let bg = if pressed {
            rgb(0x0062A8)
        } else if hov {
            rgb(0x1A8AD4)
        } else {
            rgb(0x007ACC)
        };
        draw_rounded_box(rt, brush, BTN_INSTALL_RECT, 7.0, bg, bg, 1.0);
        draw_text_rect(
            rt,
            brush,
            &self.fmt_btn_lg,
            "install",
            BTN_INSTALL_RECT,
            rgb(0xFFFFFF),
        );
    }

    unsafe fn draw_installing(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        let pct = (state.anim_ratio.clamp(0.0, 1.0) * 100.0).round() as u32;
        let pct_top = state.ring_y + 54.0;
        let pct_bot = pct_top + 28.0;
        draw_text_rect(
            rt,
            brush,
            &self.fmt_title_center,
            &format!("{pct}%"),
            rect(20.0, pct_top, WIN_WIDTH - 20.0, pct_bot),
            rgb(0xEEEEEE),
        );

        draw_rounded_box(
            rt,
            brush,
            BTN_INSTALL_RECT,
            7.0,
            rgb(0x202020),
            rgb(0x333333),
            1.0,
        );
        draw_text_rect(
            rt,
            brush,
            &self.fmt_btn,
            "installing…",
            BTN_INSTALL_RECT,
            rgb(0x777777),
        );
    }

    unsafe fn draw_installed(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        draw_text_rect(
            rt,
            brush,
            &self.fmt_title_center,
            "installed",
            rect(20.0, 118.0, WIN_WIDTH - 20.0, 140.0),
            rgb(0xEEEEEE),
        );

        // "! choose your file types in default apps !" with bold #EEEEEE exclamation marks
        let mid = "choose your file types in default apps";
        let bang = "!";
        let mw = self.measure_text_width(&self.fmt_sub, mid);
        let bw = self.measure_text_width(&self.fmt_bang, bang);
        let gap = 7.0;
        let total = bw + gap + mw + gap + bw;
        let sx = (WIN_WIDTH - total) * 0.5;
        let yt = 141.0;
        let yb = 163.0;
        draw_text_rect(rt, brush, &self.fmt_bang, bang, rect(sx, yt, sx + bw + 2.0, yb), rgb(0xEEEEEE));
        draw_text_rect(
            rt,
            brush,
            &self.fmt_sub,
            mid,
            rect(sx + bw + gap, yt, sx + bw + gap + mw + 2.0, yb),
            rgb(0x9E9E9E),
        );
        draw_text_rect(
            rt,
            brush,
            &self.fmt_bang,
            bang,
            rect(sx + bw + gap + mw + gap, yt, sx + total + 2.0, yb),
            rgb(0xEEEEEE),
        );

        // D1 buttons: "open default apps" pulses while "close" & "open" wipe from grey -> active
        let unlock_p = (state.unlock_elapsed / DONE_UNLOCK_SECS).clamp(0.0, 1.0);
        let pulse = if unlock_p < 1.0 {
            let fade_out = ((1.0 - unlock_p) / 0.18).clamp(0.0, 1.0);
            let wave = 0.5 - 0.5 * (state.unlock_elapsed * 2.0 * PI * 1.25).cos();
            wave * fade_out
        } else {
            0.0
        };
        self.draw_pulsing_default_apps_button(
            rt,
            brush,
            BTN_DEFAULT_APPS_RECT,
            "open default apps",
            state.hover == HitTarget::BtnDefaultApps,
            state.active == HitTarget::BtnDefaultApps,
            pulse,
        );

        // Base disabled/muted buttons ("open" uses a darker tone of #007ACC)
        self.draw_disabled_button(rt, brush, BTN_DONE_CLOSE_RECT, "close");
        self.draw_disabled_primary_button(rt, brush, BTN_DONE_OPEN_RECT, "open");

        // Left-to-right liquid reveal clip across both buttons
        if unlock_p > 0.002 {
            let clip_right = BTN_DONE_CLOSE_RECT.left
                + (BTN_DONE_OPEN_RECT.right - BTN_DONE_CLOSE_RECT.left) * unlock_p;
            let clip_rect = rect(
                BTN_DONE_CLOSE_RECT.left,
                BTN_DONE_CLOSE_RECT.top - 1.0,
                clip_right,
                BTN_DONE_OPEN_RECT.bottom + 1.0,
            );
            rt.PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            self.draw_secondary_button(
                rt,
                brush,
                BTN_DONE_CLOSE_RECT,
                "close",
                unlock_p >= 1.0 && state.hover == HitTarget::BtnDoneClose,
                unlock_p >= 1.0 && state.active == HitTarget::BtnDoneClose,
            );
            self.draw_primary_button(
                rt,
                brush,
                BTN_DONE_OPEN_RECT,
                "open",
                unlock_p >= 1.0 && state.hover == HitTarget::BtnDoneOpen,
                unlock_p >= 1.0 && state.active == HitTarget::BtnDoneOpen,
            );
            rt.PopAxisAlignedClip();
        }
    }

    unsafe fn draw_uninstall_confirm(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        self.draw_title_with_version(rt, brush, 114.0, 136.0, &state.version);

        // Plain muted install path
        let tw = self.measure_text_width(&self.fmt_path, &state.display_path);
        let max_w = WIN_WIDTH - 44.0;
        let w = tw.min(max_w);
        let sx = (WIN_WIDTH - w) * 0.5;
        draw_text_rect(
            rt,
            brush,
            &self.fmt_path,
            &state.display_path,
            rect(sx, 138.0, sx + w + 2.0, 158.0),
            rgb(0x777777),
        );

        // Checkbox: "delete settings & passwords"
        let hov = state.hover == HitTarget::ChkDeleteSettings;
        let (fill, border) = match (state.delete_settings, hov) {
            (true, true) => (rgb(0x1A8AD4), rgb(0x1A8AD4)),
            (true, false) => (rgb(0x007ACC), rgb(0x007ACC)),
            (false, true) => (rgb(0x2E2E2E), rgb(0x007ACC)),
            (false, false) => (rgb(0x242424), rgb(0x4A4A4A)),
        };
        draw_rounded_box(rt, brush, state.chk_box_rect, 3.0, fill, border, 1.5);
        if state.delete_settings {
            self.draw_svg_stroke(
                rt,
                brush,
                &self.geom_checkbox_check,
                (0.0, 0.0, 16.0, 16.0),
                rect(
                    state.chk_box_rect.left + 2.0,
                    state.chk_box_rect.top + 2.0,
                    state.chk_box_rect.right - 2.0,
                    state.chk_box_rect.bottom - 2.0,
                ),
                rgb(0xFFFFFF),
                2.2,
            );
        }
        draw_text_rect(
            rt,
            brush,
            &self.fmt_chk,
            "delete settings & passwords",
            rect(
                state.chk_box_rect.right + 6.0,
                state.chk_rect.top,
                state.chk_rect.right + 4.0,
                state.chk_rect.bottom,
            ),
            rgb(0xCCCCCC),
        );

        self.draw_secondary_button(
            rt,
            brush,
            BTN_UNINST_CANCEL_RECT,
            "cancel",
            state.hover == HitTarget::BtnUninstallCancel,
            state.active == HitTarget::BtnUninstallCancel,
        );
        self.draw_danger_button(
            rt,
            brush,
            BTN_UNINST_CONFIRM_RECT,
            "uninstall",
            state.hover == HitTarget::BtnUninstallConfirm,
            state.active == HitTarget::BtnUninstallConfirm,
        );
    }

    unsafe fn draw_uninstalling(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        let pct = (state.anim_ratio.clamp(0.0, 1.0) * 100.0).round() as u32;
        draw_text_rect(
            rt,
            brush,
            &self.fmt_title_center,
            &format!("{pct}%"),
            rect(20.0, 128.0, WIN_WIDTH - 20.0, 152.0),
            rgb(0xEEEEEE),
        );
        draw_text_rect(
            rt,
            brush,
            &self.fmt_sub,
            "removing files & entries",
            rect(20.0, 158.0, WIN_WIDTH - 20.0, 182.0),
            rgb(0xFF8A8A),
        );
        draw_rounded_box(
            rt,
            brush,
            BTN_UNINST_CLOSE_RECT,
            7.0,
            rgb(0x202020),
            rgb(0x333333),
            1.0,
        );
        draw_text_rect(
            rt,
            brush,
            &self.fmt_btn,
            "uninstalling…",
            BTN_UNINST_CLOSE_RECT,
            rgb(0x777777),
        );
    }

    unsafe fn draw_uninstalled(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        draw_text_rect(
            rt,
            brush,
            &self.fmt_title_center,
            "uninstalled",
            rect(20.0, 122.0, WIN_WIDTH - 20.0, 146.0),
            rgb(0xEEEEEE),
        );
        let note = if state.delete_settings {
            "settings & passwords removed"
        } else {
            "settings kept"
        };
        draw_text_rect(
            rt,
            brush,
            &self.fmt_sub,
            note,
            rect(20.0, 152.0, WIN_WIDTH - 20.0, 176.0),
            rgb(0x9E9E9E),
        );
        self.draw_secondary_button(
            rt,
            brush,
            BTN_UNINST_CLOSE_RECT,
            "close",
            state.hover == HitTarget::BtnUninstalledClose,
            state.active == HitTarget::BtnUninstalledClose,
        );
    }

    unsafe fn draw_error(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        draw_text_rect(
            rt,
            brush,
            &self.fmt_title_center,
            &state.error_title,
            rect(20.0, 118.0, WIN_WIDTH - 20.0, 140.0),
            rgb(0xFF8A8A),
        );
        draw_text_rect(
            rt,
            brush,
            &self.fmt_sub_wrap,
            &state.error_message,
            rect(22.0, 144.0, WIN_WIDTH - 22.0, 194.0),
            rgb(0xCCCCCC),
        );
        self.draw_secondary_button(
            rt,
            brush,
            BTN_ERROR_CLOSE_RECT,
            "close",
            state.hover == HitTarget::BtnErrorClose,
            state.active == HitTarget::BtnErrorClose,
        );
    }

    unsafe fn draw_disabled_button(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        r: D2D_RECT_F,
        label: &str,
    ) {
        draw_rounded_box(rt, brush, r, 7.0, rgb(0x202020), rgb(0x303030), 1.0);
        draw_text_rect(rt, brush, &self.fmt_btn, label, r, rgb(0x666666));
    }

    unsafe fn draw_disabled_primary_button(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        r: D2D_RECT_F,
        label: &str,
    ) {
        draw_rounded_box(rt, brush, r, 7.0, rgb(0x0F354F), rgb(0x144466), 1.0);
        draw_text_rect(rt, brush, &self.fmt_btn, label, r, rgb(0x6FA1C4));
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_pulsing_default_apps_button(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        r: D2D_RECT_F,
        label: &str,
        hovered: bool,
        pressed: bool,
        pulse: f32,
    ) {
        let (base_bg, base_bd, base_fg) = if pressed {
            (rgb(0x1E1E1E), rgb(0x007ACC), rgb(0xFFFFFF))
        } else if hovered {
            (rgb(0x333333), rgb(0x555555), rgb(0xFFFFFF))
        } else {
            (rgb(0x262626), rgb(0x3E3E3E), rgb(0xCCCCCC))
        };
        let bg = if pressed || hovered {
            base_bg
        } else {
            lerp_color(base_bg, rgb(0x182D40), pulse)
        };
        let bd = if pressed || hovered {
            base_bd
        } else {
            lerp_color(base_bd, rgb(0x1A8AD4), pulse)
        };
        let fg = if pressed || hovered {
            base_fg
        } else {
            lerp_color(base_fg, rgb(0xFFFFFF), pulse)
        };
        draw_rounded_box(rt, brush, r, 7.0, bg, bd, 1.0 + 0.5 * pulse);
        draw_text_rect(rt, brush, &self.fmt_btn, label, r, fg);
    }

    unsafe fn draw_primary_button(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        r: D2D_RECT_F,
        label: &str,
        hovered: bool,
        pressed: bool,
    ) {
        let bg = if pressed {
            rgb(0x0062A8)
        } else if hovered {
            rgb(0x1A8AD4)
        } else {
            rgb(0x007ACC)
        };
        draw_rounded_box(rt, brush, r, 7.0, bg, bg, 1.0);
        draw_text_rect(rt, brush, &self.fmt_btn, label, r, rgb(0xFFFFFF));
    }

    unsafe fn draw_secondary_button(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        r: D2D_RECT_F,
        label: &str,
        hovered: bool,
        pressed: bool,
    ) {
        let (bg, border, fg) = if pressed {
            (rgb(0x1E1E1E), rgb(0x007ACC), rgb(0xFFFFFF))
        } else if hovered {
            (rgb(0x333333), rgb(0x555555), rgb(0xFFFFFF))
        } else {
            (rgb(0x262626), rgb(0x3E3E3E), rgb(0xCCCCCC))
        };
        draw_rounded_box(rt, brush, r, 7.0, bg, border, 1.0);
        draw_text_rect(rt, brush, &self.fmt_btn, label, r, fg);
    }

    unsafe fn draw_danger_button(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        r: D2D_RECT_F,
        label: &str,
        hovered: bool,
        pressed: bool,
    ) {
        let (bg, border, fg) = if pressed {
            (rgb(0x251316), rgb(0xFF6B6B), rgb(0xFF9AA3))
        } else if hovered {
            (rgb(0x3E2024), rgb(0xFF6B6B), rgb(0xFF9AA3))
        } else {
            (rgb(0x2E181B), rgba(0xDC3545, 0.8), rgb(0xFF6B6B))
        };
        draw_rounded_box(rt, brush, r, 7.0, bg, border, 1.0);
        draw_text_rect(rt, brush, &self.fmt_btn, label, r, fg);
    }

    unsafe fn draw_progress_arc(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        cx: f32,
        cy: f32,
        radius: f32,
        stroke_width: f32,
        ratio: f32,
        color: D2D1_COLOR_F,
    ) {
        let clamped = ratio.clamp(0.0, 1.0);
        if clamped <= 0.001 {
            return;
        }
        brush.SetColor(&color);
        if clamped >= 0.999 {
            rt.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { X: cx, Y: cy },
                    radiusX: radius,
                    radiusY: radius,
                },
                brush,
                stroke_width,
                Some(&self.round_stroke),
            );
            return;
        }

        let start_angle = -PI * 0.5;
        let end_angle = start_angle + clamped * 2.0 * PI;
        let sx = cx + radius * start_angle.cos();
        let sy = cy + radius * start_angle.sin();
        let ex = cx + radius * end_angle.cos();
        let ey = cy + radius * end_angle.sin();

        let Ok(geom) = self.d2d_factory.CreatePathGeometry() else {
            return;
        };
        let Ok(sink) = geom.Open() else { return };
        sink.BeginFigure(Vector2 { X: sx, Y: sy }, D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: Vector2 { X: ex, Y: ey },
            size: D2D_SIZE_F {
                width: radius,
                height: radius,
            },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: if clamped > 0.5 {
                D2D1_ARC_SIZE_LARGE
            } else {
                D2D1_ARC_SIZE_SMALL
            },
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        if sink.Close().is_ok() {
            rt.DrawGeometry(&geom, brush, stroke_width, Some(&self.round_stroke));
        }
    }

    /// Draws ArchiveHelper's checkmark progressively from left tip -> bottom corner -> right tip.
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_check_reveal(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        cx: f32,
        cy: f32,
        scale: f32,
        reveal: f32,
        color: D2D1_COLOR_F,
    ) {
        let p0 = Vector2 {
            X: cx + (0.0 - 6.0) * scale,
            Y: cy + (5.3 - 4.8) * scale,
        };
        let p1 = Vector2 {
            X: cx + (4.1 - 6.0) * scale,
            Y: cy + (9.6 - 4.8) * scale,
        };
        let p2 = Vector2 {
            X: cx + (12.0 - 6.0) * scale,
            Y: cy + (0.0 - 4.8) * scale,
        };
        let l1 = ((p1.X - p0.X).powi(2) + (p1.Y - p0.Y).powi(2)).sqrt();
        let l2 = ((p2.X - p1.X).powi(2) + (p2.Y - p1.Y).powi(2)).sqrt();
        let dist = reveal.clamp(0.0, 1.0) * (l1 + l2);

        let Ok(geom) = self.d2d_factory.CreatePathGeometry() else {
            return;
        };
        let Ok(sink) = geom.Open() else { return };
        sink.BeginFigure(p0, D2D1_FIGURE_BEGIN_HOLLOW);
        if dist <= l1 {
            let f = if l1 > 0.0 { dist / l1 } else { 1.0 };
            sink.AddLine(Vector2 {
                X: p0.X + (p1.X - p0.X) * f,
                Y: p0.Y + (p1.Y - p0.Y) * f,
            });
        } else {
            sink.AddLine(p1);
            let f = if l2 > 0.0 {
                ((dist - l1) / l2).clamp(0.0, 1.0)
            } else {
                1.0
            };
            sink.AddLine(Vector2 {
                X: p1.X + (p2.X - p1.X) * f,
                Y: p1.Y + (p2.Y - p1.Y) * f,
            });
        }
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        if sink.Close().is_ok() {
            brush.SetColor(&color);
            rt.DrawGeometry(&geom, brush, 2.15 * scale, Some(&self.round_stroke));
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
        stroke_width_vb: f32,
    ) {
        let mut mat = viewbox_matrix(vb.0, vb.1, vb.2, vb.3, target);
        mat.M32 += chrome::TITLEBAR_HEIGHT;
        rt.SetTransform(&mat);
        brush.SetColor(&color);
        rt.DrawGeometry(geom, brush, stroke_width_vb, Some(&self.round_stroke));
        rt.SetTransform(&chrome::client_transform());
    }
}

unsafe fn draw_rounded_box(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    r: D2D_RECT_F,
    radius: f32,
    fill: D2D1_COLOR_F,
    border: D2D1_COLOR_F,
    border_width: f32,
) {
    brush.SetColor(&fill);
    rt.FillRoundedRectangle(
        &D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: radius,
            radiusY: radius,
        },
        brush,
    );
    if border_width > 0.0 {
        let inset = border_width * 0.5;
        let br = (radius - inset).max(0.0);
        brush.SetColor(&border);
        rt.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: rect(r.left + inset, r.top + inset, r.right - inset, r.bottom - inset),
                radiusX: br,
                radiusY: br,
            },
            brush,
            border_width,
            None,
        );
    }
}

unsafe fn draw_text_rect(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    fmt: &IDWriteTextFormat,
    text: &str,
    r: D2D_RECT_F,
    color: D2D1_COLOR_F,
) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    brush.SetColor(&color);
    rt.DrawText(
        &wide,
        fmt,
        &r,
        brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );
}

fn extract_largest_png_from_ico(ico: &[u8]) -> Option<&[u8]> {
    if ico.len() < 6 {
        return None;
    }
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let mut best: Option<(u32, &[u8])> = None;
    for i in 0..count {
        let off = 6 + i * 16;
        if off + 16 > ico.len() {
            break;
        }
        let w = if ico[off] == 0 { 256u32 } else { ico[off] as u32 };
        let sz = u32::from_le_bytes([ico[off + 8], ico[off + 9], ico[off + 10], ico[off + 11]]) as usize;
        let ioff = u32::from_le_bytes([ico[off + 12], ico[off + 13], ico[off + 14], ico[off + 15]]) as usize;
        if ioff + sz <= ico.len() && &ico[ioff..ioff + 4] == b"\x89PNG" {
            let slice = &ico[ioff..ioff + sz];
            if best.is_none_or(|(bw, _)| w > bw) {
                best = Some((w, slice));
            }
        }
    }
    best.map(|(_, s)| s)
}

unsafe fn load_app_icon_bitmap(rt: &ID2D1HwndRenderTarget, ico: &[u8]) -> Option<ID2D1Bitmap> {
    let png = extract_largest_png_from_ico(ico)?;
    let stream = SHCreateMemStream(Some(png))?;
    let factory: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
    let decoder = factory
        .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
        .ok()?;
    let frame = decoder.GetFrame(0).ok()?;
    let converter = factory.CreateFormatConverter().ok()?;
    converter
        .Initialize(
            &frame,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .ok()?;
    rt.CreateBitmapFromWicBitmap(&converter, None).ok()
}

fn resolve_ui_font_family(dwrite: &IDWriteFactory) -> HSTRING {
    unsafe {
        let mut collection = None;
        if dwrite.GetSystemFontCollection(&mut collection, false).is_ok() {
            if let Some(collection) = collection {
                let var_name = HSTRING::from("Segoe UI Variable Text");
                let mut idx = 0u32;
                let mut exists = BOOL(0);
                if collection
                    .FindFamilyName(&var_name, &mut idx, &mut exists)
                    .is_ok()
                    && exists.as_bool()
                {
                    return var_name;
                }
            }
        }
    }
    HSTRING::from("Segoe UI")
}

unsafe fn make_text_format(
    dwrite: &IDWriteFactory,
    family: &HSTRING,
    weight: DWRITE_FONT_WEIGHT,
    size: f32,
    align: DWRITE_TEXT_ALIGNMENT,
    valign: DWRITE_PARAGRAPH_ALIGNMENT,
) -> Result<IDWriteTextFormat> {
    let fmt = dwrite.CreateTextFormat(
        family,
        None,
        weight,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        size,
        w!(""),
    )?;
    fmt.SetTextAlignment(align)?;
    fmt.SetParagraphAlignment(valign)?;
    Ok(fmt)
}
