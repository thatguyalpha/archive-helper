use std::f32::consts::PI;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1PathGeometry, ID2D1SolidColorBrush,
    ID2D1StrokeStyle, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL,
    D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINE_JOIN_ROUND, D2D1_PRESENT_OPTIONS_NONE,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteInlineObject, IDWriteTextFormat,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows_core::{w, BOOL, HSTRING, Result};
use windows_numerics::{Matrix3x2, Vector2};

use crate::chrome::{self, ChromeState};
use crate::icon_cache::D2dIconCache;
use crate::svg_path::build_svg_path_geometry;
use crate::ui_types::{
    format_bytes, operation_control_rects, password_modal_rects, portable_modal_rects, rect, rgb,
    rgba, single_zip_modal_rects, CheckboxId, CheckboxLayout, DragHighlight, HitTarget, UiState,
    BTN_ADMIN_RECT, BTN_ALWAYS_ON_TOP_RECT, BTN_EXIT_RECT, BTN_FOLDER_UNZIP_RECT,
    BTN_FOLDER_ZIP_RECT, BTN_SETTINGS_RECT, BTN_UNIT_MODE_RECT, BTN_UPDATE_RECT, DROP_UNZIP_RECT,
    DROP_ZIP_RECT, WINDOW_HEIGHT, WINDOW_WIDTH,
};
use crate::updater::UpdateStatus;

const ICON_ICO: &[u8] = include_bytes!("../icons/icon.ico");
const FOLDER_SVG: &str = "M 40,130 L 40,400 A 30,30 0 0 0 70,430 L 445,430 A 30,30 0 0 0 475,400 L 475,157 A 30,30 0 0 0 445,127 L 290,127 C 265,127 240,82 212,82 L 70,82 A 30,30 0 0 0 40,112 Z M 189,260 A 63,63 0 1 0 315,260 A 63,63 0 1 0 189,260 Z M 308,316 L 354,362";
const CHECKBOX_CHECK_SVG: &str = "M 2.5,7.5 L 6,11 L 13.5,3.5";
const BADGE_CHECK_SVG: &str = "M 0,5.3 L 4.1,9.6 L 12.0,0";
const QUEUE_CHECK_SVG: &str = "M 5,10.2 L 8.4,13.6 L 15,7";
const QUEUE_ERR_SVG: &str = "M 6,6 L 14,14 M 14,6 L 6,14";
const QUEUE_CANCEL_SVG: &str = "M 6,10 L 14,10";
const PAUSE_SVG: &str = "M 8,5 L 8,19 M 16,5 L 16,19";
const PLAY_SVG: &str = "M 8,5.5 L 18.5,12 L 8,18.5 Z";
const CANCEL_SVG: &str = "M 7,7 L 17,17 M 17,7 L 7,17";
const SHIELD_SVG: &str = "M 101.62,12.55 C 123.71,4.45 150.15,6.65 169.40,20.70 C 190.26,34.18 215.41,39.67 240.01,39.97 C 239.99,60.65 240.01,81.32 240.00,102.00 C 239.15,130.70 227.12,158.16 209.60,180.59 C 187.80,208.60 158.72,230.05 128.00,247.38 C 97.08,229.94 67.82,208.32 45.98,180.04 C 28.67,157.72 16.83,130.44 16.00,101.96 C 16.00,81.29 16.01,60.63 15.99,39.96 C 37.49,39.74 59.21,35.47 78.40,25.53 C 86.33,21.52 93.11,15.42 101.62,12.55 Z";
const THUMBTACK_ON_SVG: &str = "M160 96C160 78.3 174.3 64 192 64L448 64C465.7 64 480 78.3 480 96C480 113.7 465.7 128 448 128L418.5 128L428.8 262.1C465.9 283.3 494.6 318.5 507 361.8L510.8 375.2C513.6 384.9 511.6 395.2 505.6 403.3C499.6 411.4 490 416 480 416L160 416C150 416 140.5 411.3 134.5 403.3C128.5 395.3 126.5 384.9 129.3 375.2L133 361.8C145.4 318.5 174 283.3 211.2 262.1L221.5 128L192 128C174.3 128 160 113.7 160 96zM288 464L352 464L352 576C352 593.7 337.7 608 320 608C302.3 608 288 593.7 288 576L288 464z";
const THUMBTACK_OFF_SVG: &str = "M73 39.1C63.6 29.7 48.4 29.7 39.1 39.1C29.8 48.5 29.7 63.7 39 73.1L567 601.1C576.4 610.5 591.6 610.5 600.9 601.1C610.2 591.7 610.3 576.5 600.9 567.2L449.8 416L480 416C490 416 499.5 411.3 505.5 403.3C511.5 395.3 513.5 384.9 510.7 375.2L507 361.8C494.6 318.5 466 283.3 428.8 262.1L418.5 128L448 128C465.7 128 480 113.7 480 96C480 78.3 465.7 64 448 64L192 64C184.6 64 177.9 66.5 172.5 70.6L222.1 120.3L217.3 183.4L73 39.1zM314.2 416L181.7 283.6C159 304.1 141.9 331 133 361.9L129.2 375.3C126.4 385 128.4 395.3 134.4 403.4C140.4 411.5 150 416 160 416L314.2 416zM288 576C288 593.7 302.3 608 320 608C337.7 608 352 593.7 352 576L352 464L288 464L288 576z";
const EXIT_SVG: &str = "M 172.68 25.92 C 261.84 25.89 351.00 25.89 440.17 25.92 C 440.21 154.65 440.15 283.38 440.19 412.11 C 351.01 412.05 261.83 412.16 172.65 412.05 C 172.67 387.38 172.60 362.70 172.68 338.03 C 182.90 338.01 193.12 338.02 203.34 338.02 C 203.40 352.48 203.24 366.94 203.42 381.39 C 271.89 381.21 340.36 381.54 408.82 381.23 C 363.55 366.30 318.28 351.36 273.00 336.46 C 272.98 258.16 273.01 179.87 272.99 101.58 C 318.33 86.58 363.67 71.61 409.04 56.72 C 340.49 56.57 271.94 56.76 203.39 56.62 C 203.22 71.08 203.37 85.54 203.32 100.00 C 193.10 100.00 182.88 100.00 172.66 100.00 C 172.67 75.31 172.64 50.62 172.68 25.92 M 293.47 207.37 C 287.91 211.38 287.53 219.57 289.65 225.57 C 290.66 228.87 294.06 232.63 297.81 230.88 C 301.96 228.69 303.10 223.52 303.33 219.21 C 303.21 215.19 302.36 210.61 299.05 207.94 C 297.56 206.61 295.17 206.15 293.47 207.37 Z M 148.81 130.31 C 181.71 159.86 214.60 189.43 247.48 219.00 C 214.61 248.62 181.68 278.17 148.79 307.76 C 148.91 290.29 148.77 272.83 148.86 255.36 C 112.47 255.52 76.08 255.35 39.68 255.44 C 39.63 231.15 39.74 206.85 39.69 182.55 C 76.08 182.60 112.46 182.47 148.85 182.62 C 148.77 165.18 148.84 147.74 148.81 130.31 Z";
const UPDATE_ARROW_SVG: &str = "M 12,15 L 12,3 M 21,15 L 21,19 A 2,2 0 0 1 19,21 L 5,21 A 2,2 0 0 1 3,19 L 3,15 M 7,10 L 12,15 L 17,10";
const UPDATE_RESTART_ARC_SVG: &str = "M 21,12 A 9,9 0 1 1 12,3 C 14.52,3 16.93,4 18.74,5.74 L 21,8";
const UPDATE_RESTART_ARROW_SVG: &str = "M 21,3 L 21,8 L 16,8";
const UPDATE_CHECK_SVG: &str = "M 20,6 L 9,17 L 4,12";
const FOLLOW_CROSSHAIR_SVG: &str = "M 8,1 L 8,4 M 8,12 L 8,15 M 1,8 L 4,8 M 12,8 L 15,8";
const GEAR_SVG: &str = "M 12,15 A 3,3 0 1 0 12,9 A 3,3 0 1 0 12,15 Z M 19.4,15 A 1.65,1.65 0 0 0 19.73,16.82 L 19.79,16.88 A 2,2 0 1 1 16.96,19.71 L 16.9,19.65 A 1.65,1.65 0 0 0 15.08,19.32 A 1.65,1.65 0 0 0 14,20.85 L 14,21 A 2,2 0 1 1 10,21 L 10,20.91 A 1.65,1.65 0 0 0 8.91,19.4 A 1.65,1.65 0 0 0 7.09,19.73 L 7.03,19.79 A 2,2 0 1 1 4.2,16.96 L 4.26,16.9 A 1.65,1.65 0 0 0 4.59,15.08 A 1.65,1.65 0 0 0 3.06,14 L 3,14 A 2,2 0 1 1 3,10 L 3.09,10 A 1.65,1.65 0 0 0 4.6,8.91 A 1.65,1.65 0 0 0 4.27,7.09 L 4.21,7.03 A 2,2 0 1 1 7.04,4.2 L 7.1,4.26 A 1.65,1.65 0 0 0 8.92,4.59 L 9,4.59 A 1.65,1.65 0 0 0 10,3.08 L 10,3 A 2,2 0 1 1 14,3 L 14,3.09 A 1.65,1.65 0 0 0 15.08,4.6 A 1.65,1.65 0 0 0 16.9,4.27 L 16.96,4.21 A 2,2 0 1 1 19.79,7.04 L 19.73,7.1 A 1.65,1.65 0 0 0 19.4,8.92 L 19.4,9 A 1.65,1.65 0 0 0 20.92,10 L 21,10 A 2,2 0 1 1 21,14 L 20.91,14 A 1.65,1.65 0 0 0 19.4,15 Z";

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
    icon_cache: D2dIconCache,

    round_stroke: ID2D1StrokeStyle,
    round_join_stroke: ID2D1StrokeStyle,

    geom_folder: ID2D1PathGeometry,
    geom_checkbox_check: ID2D1PathGeometry,
    geom_badge_check: ID2D1PathGeometry,
    geom_queue_check: ID2D1PathGeometry,
    geom_queue_err: ID2D1PathGeometry,
    geom_queue_cancel: ID2D1PathGeometry,
    geom_pause: ID2D1PathGeometry,
    geom_play: ID2D1PathGeometry,
    geom_cancel: ID2D1PathGeometry,
    geom_shield: ID2D1PathGeometry,
    geom_thumbtack_on: ID2D1PathGeometry,
    geom_thumbtack_off: ID2D1PathGeometry,
    geom_exit: ID2D1PathGeometry,
    geom_update_arrow: ID2D1PathGeometry,
    geom_update_restart_arc: ID2D1PathGeometry,
    geom_update_restart_arrow: ID2D1PathGeometry,
    geom_update_check: ID2D1PathGeometry,
    geom_follow: ID2D1PathGeometry,
    geom_gear: ID2D1PathGeometry,

    fmt_card_label: IDWriteTextFormat,
    fmt_checkbox: IDWriteTextFormat,
    fmt_counter: IDWriteTextFormat,
    fmt_counter_compact: IDWriteTextFormat,
    fmt_summary_compact: IDWriteTextFormat,
    fmt_unit: IDWriteTextFormat,
    fmt_queue_empty: IDWriteTextFormat,
    fmt_queue_name: IDWriteTextFormat,
    fmt_queue_stats: IDWriteTextFormat,
    fmt_queue_footer: IDWriteTextFormat,
    fmt_follow_btn: IDWriteTextFormat,
    fmt_modal_label: IDWriteTextFormat,
    fmt_modal_subtext: IDWriteTextFormat,
    fmt_modal_err: IDWriteTextFormat,
    fmt_modal_btn: IDWriteTextFormat,
    fmt_chrome_title: IDWriteTextFormat,
    _ellipsis_trimming: IDWriteInlineObject,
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

            let round_join_stroke = d2d_factory.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    ..Default::default()
                },
                None,
            )?;

            let ui_family = resolve_ui_font_family(&dwrite_factory);
            let mono_family = HSTRING::from("Consolas");

            let fmt_card_label = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                22.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_checkbox = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_NORMAL,
                13.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_counter = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                18.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_counter_compact = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                13.5,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_summary_compact = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_NORMAL,
                12.5,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_unit = make_text_format(
                &dwrite_factory,
                &mono_family,
                DWRITE_FONT_WEIGHT_BOLD,
                11.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_queue_empty = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_NORMAL,
                12.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_queue_name = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_NORMAL,
                11.5,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_queue_stats = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_NORMAL,
                11.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_queue_footer = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_NORMAL,
                11.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_follow_btn = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_MEDIUM,
                11.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_modal_label = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                14.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            )?;
            let fmt_modal_subtext = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_NORMAL,
                12.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            )?;
            let fmt_modal_err = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_NORMAL,
                11.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            )?;
            let fmt_modal_btn = make_text_format(
                &dwrite_factory,
                &ui_family,
                DWRITE_FONT_WEIGHT_MEDIUM,
                12.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;

            let ellipsis_trimming = dwrite_factory.CreateEllipsisTrimmingSign(&fmt_queue_name)?;
            fmt_queue_name.SetTrimming(
                &DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                },
                &ellipsis_trimming,
            )?;
            fmt_queue_name.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            fmt_queue_stats.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            fmt_counter_compact.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            fmt_summary_compact.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            fmt_modal_subtext.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;

            let fmt_chrome_title = chrome::create_title_format(&dwrite_factory)?;

            let mut renderer = Self {
                hwnd,
                geom_folder: build_svg_path_geometry(&d2d_factory, FOLDER_SVG)?,
                geom_checkbox_check: build_svg_path_geometry(&d2d_factory, CHECKBOX_CHECK_SVG)?,
                geom_badge_check: build_svg_path_geometry(&d2d_factory, BADGE_CHECK_SVG)?,
                geom_queue_check: build_svg_path_geometry(&d2d_factory, QUEUE_CHECK_SVG)?,
                geom_queue_err: build_svg_path_geometry(&d2d_factory, QUEUE_ERR_SVG)?,
                geom_queue_cancel: build_svg_path_geometry(&d2d_factory, QUEUE_CANCEL_SVG)?,
                geom_pause: build_svg_path_geometry(&d2d_factory, PAUSE_SVG)?,
                geom_play: build_svg_path_geometry(&d2d_factory, PLAY_SVG)?,
                geom_cancel: build_svg_path_geometry(&d2d_factory, CANCEL_SVG)?,
                geom_shield: build_svg_path_geometry(&d2d_factory, SHIELD_SVG)?,
                geom_thumbtack_on: build_svg_path_geometry(&d2d_factory, THUMBTACK_ON_SVG)?,
                geom_thumbtack_off: build_svg_path_geometry(&d2d_factory, THUMBTACK_OFF_SVG)?,
                geom_exit: build_svg_path_geometry(&d2d_factory, EXIT_SVG)?,
                geom_update_arrow: build_svg_path_geometry(&d2d_factory, UPDATE_ARROW_SVG)?,
                geom_update_restart_arc: build_svg_path_geometry(
                    &d2d_factory,
                    UPDATE_RESTART_ARC_SVG,
                )?,
                geom_update_restart_arrow: build_svg_path_geometry(
                    &d2d_factory,
                    UPDATE_RESTART_ARROW_SVG,
                )?,
                geom_update_check: build_svg_path_geometry(&d2d_factory, UPDATE_CHECK_SVG)?,
                geom_follow: build_svg_path_geometry(&d2d_factory, FOLLOW_CROSSHAIR_SVG)?,
                geom_gear: build_svg_path_geometry(&d2d_factory, GEAR_SVG)?,
                d2d_factory,
                dwrite_factory,
                rt: None,
                brush: None,
                icon_cache: D2dIconCache::new(),
                round_stroke,
                round_join_stroke,
                fmt_card_label,
                fmt_checkbox,
                fmt_counter,
                fmt_counter_compact,
                fmt_summary_compact,
                fmt_unit,
                fmt_queue_empty,
                fmt_queue_name,
                fmt_queue_stats,
                fmt_queue_footer,
                fmt_follow_btn,
                fmt_modal_label,
                fmt_modal_subtext,
                fmt_modal_err,
                fmt_modal_btn,
                fmt_chrome_title,
                _ellipsis_trimming: ellipsis_trimming,
            };
            renderer.ensure_render_target()?;
            Ok(renderer)
        }
    }

    pub fn ui_font_family_name(&self) -> HSTRING {
        resolve_ui_font_family(&self.dwrite_factory)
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
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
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
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let rt = self
                .d2d_factory
                .CreateHwndRenderTarget(&rt_props, &hwnd_props)?;
            let brush = rt.CreateSolidColorBrush(&rgb(0xFFFFFF), None)?;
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

    pub fn compute_checkbox_layouts(&self) -> Vec<CheckboxLayout> {
        let specs: [(&[(&str, CheckboxId, HitTarget)], f32, f32); 4] = [
            (
                &[
                    ("delete original", CheckboxId::DeleteZip, HitTarget::ChkDeleteZip),
                    ("fast", CheckboxId::FastZip, HitTarget::ChkFastZip),
                    ("predict ext", CheckboxId::PredictExt, HitTarget::ChkPredictExt),
                ],
                169.0,
                208.0,
            ),
            (
                &[
                    ("keep mtime", CheckboxId::KeepMtimeZip, HitTarget::ChkKeepMtimeZip),
                    ("single zip", CheckboxId::SingleFolderZip, HitTarget::ChkSingleFolderZip),
                ],
                169.0,
                230.0,
            ),
            (
                &[
                    ("delete original", CheckboxId::DeleteUnzip, HitTarget::ChkDeleteUnzip),
                    ("fast", CheckboxId::FastUnzip, HitTarget::ChkFastUnzip),
                    ("keep top dir", CheckboxId::KeepTopDir, HitTarget::ChkKeepTopDir),
                ],
                485.0,
                208.0,
            ),
            (
                &[("keep mtime", CheckboxId::KeepMtimeUnzip, HitTarget::ChkKeepMtimeUnzip)],
                485.0,
                230.0,
            ),
        ];

        let mut out = Vec::with_capacity(9);
        for (items, center_x, y) in specs {
            let mut widths = Vec::with_capacity(items.len());
            let mut total_w = 0.0f32;
            for (idx, (label, _, _)) in items.iter().enumerate() {
                let text_w = self.measure_text_width(&self.fmt_checkbox, label);
                let item_w = 16.0 + 6.0 + text_w;
                widths.push(item_w);
                total_w += item_w;
                if idx + 1 < items.len() {
                    total_w += 10.0;
                }
            }

            let mut x = (center_x - total_w * 0.5).round();
            for ((label, id, hit), item_w) in items.iter().zip(widths) {
                let box_rect = rect(x, y, x + 16.0, y + 16.0);
                let full_rect = rect(x, y, x + item_w, y + 16.0);
                out.push(CheckboxLayout {
                    id: *id,
                    hit: *hit,
                    label,
                    rect: full_rect,
                    box_rect,
                    text_x: x + 22.0,
                });
                x += item_w + 10.0;
            }
        }
        out
    }

    pub fn compute_password_save_rects(&self) -> (D2D_RECT_F, D2D_RECT_F) {
        let (box_rect, _, cancel_rect, submit_rect) = password_modal_rects();
        let x = box_rect.left + 16.0;
        let cy = (submit_rect.top + submit_rect.bottom) * 0.5;
        let tw = self.measure_text_width(&self.fmt_checkbox, "save pass");
        let max_right = (cancel_rect.left - 8.0).max(x + 20.0);
        let full_rect = rect(x, cy - 8.0, (x + 15.0 + 5.0 + tw).min(max_right), cy + 8.0);
        let box_r = rect(x, cy - 7.5, x + 15.0, cy + 7.5);
        (full_rect, box_r)
    }

    pub fn measure_text_width(&self, fmt: &IDWriteTextFormat, text: &str) -> f32 {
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

    pub fn paint(&mut self, state: &UiState, chrome_state: &ChromeState) {
        if self.ensure_render_target().is_err() {
            return;
        }
        let Some(rt) = self.rt.clone() else { return };
        let Some(brush) = self.brush.clone() else { return };
        let app_icon = self.icon_cache.get_or_create_ah(&rt, ICON_ICO);

        unsafe {
            rt.BeginDraw();
            rt.SetTransform(&identity_matrix());
            rt.Clear(Some(&rgb(0x161616)));
            rt.SetTransform(&chrome::client_transform());

            self.draw_cards(&rt, &brush, state);
            self.draw_checkboxes(&rt, &brush, state);
            self.draw_bottom_bar(&rt, &brush, state);

            if state.popup_alpha > 0.01 {
                self.draw_queue_popup(&rt, &brush, state);
            }
            if state.single_zip_modal.visible {
                self.draw_single_zip_modal(&rt, &brush, state);
            } else if state.portable_modal.visible {
                self.draw_portable_modal(&rt, &brush, state);
            } else if state.password_modal.visible {
                self.draw_password_modal(&rt, &brush, state);
            }

            rt.SetTransform(&identity_matrix());
            chrome::draw_chrome(
                &rt,
                &brush,
                &self.fmt_chrome_title,
                app_icon.as_ref(),
                WINDOW_WIDTH,
                WINDOW_HEIGHT + chrome::TITLEBAR_HEIGHT,
                chrome_state,
            );

            let hr = rt.EndDraw(None, None);
            if hr.is_err() {
                self.rt = None;
                self.brush = None;
                self.icon_cache.clear();
            }
        }
    }

    unsafe fn draw_cards(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        // Zip card
        let zip_border = if state.drag_highlight == DragHighlight::DropZip {
            rgb(0x007ACC)
        } else if state.hover_target == HitTarget::DropZip {
            rgb(0x484848)
        } else {
            rgb(0x383838)
        };
        draw_rounded_box(rt, brush, DROP_ZIP_RECT, 10.0, rgb(0x202020), zip_border, 2.0);
        draw_text_rect(
            rt,
            brush,
            &self.fmt_card_label,
            "drag to zip",
            DROP_ZIP_RECT,
            rgb(0xEEEEEE),
        );

        // Unzip card
        let unzip_border = if state.drag_highlight == DragHighlight::DropUnzip {
            rgb(0x28A745)
        } else if state.hover_target == HitTarget::DropUnzip {
            rgb(0x484848)
        } else {
            rgb(0x383838)
        };
        draw_rounded_box(rt, brush, DROP_UNZIP_RECT, 10.0, rgb(0x202020), unzip_border, 2.0);
        draw_text_rect(
            rt,
            brush,
            &self.fmt_card_label,
            "drag to unzip",
            DROP_UNZIP_RECT,
            rgb(0xEEEEEE),
        );

        // Folder zip button
        let zip_folder_hover = state.hover_target == HitTarget::BtnFolderZip
            || state.drag_highlight == DragHighlight::BtnFolderZip;
        let zip_folder_bg = if zip_folder_hover { rgb(0x333333) } else { rgb(0x262626) };
        let zip_folder_border = if state.drag_highlight == DragHighlight::BtnFolderZip
            || state.custom_zip_dest.is_some()
        {
            rgb(0x007ACC)
        } else if zip_folder_hover {
            rgb(0x555555)
        } else {
            rgb(0x3E3E3E)
        };
        draw_rounded_box(
            rt,
            brush,
            BTN_FOLDER_ZIP_RECT,
            8.0,
            zip_folder_bg,
            zip_folder_border,
            2.0,
        );
        self.draw_svg_stroke(
            rt,
            brush,
            &self.geom_folder,
            (15.0, 57.0, 485.0, 398.0),
            centered_box(BTN_FOLDER_ZIP_RECT, 26.0, 26.0, 0.0, -1.0),
            rgb(0xDDDDDD),
            42.0,
            &self.round_stroke,
        );

        // Folder unzip button
        let unzip_folder_hover = state.hover_target == HitTarget::BtnFolderUnzip
            || state.drag_highlight == DragHighlight::BtnFolderUnzip;
        let unzip_folder_bg = if unzip_folder_hover { rgb(0x333333) } else { rgb(0x262626) };
        let unzip_folder_border = if state.drag_highlight == DragHighlight::BtnFolderUnzip
            || state.custom_unzip_dest.is_some()
        {
            rgb(0x28A745)
        } else if unzip_folder_hover {
            rgb(0x555555)
        } else {
            rgb(0x3E3E3E)
        };
        draw_rounded_box(
            rt,
            brush,
            BTN_FOLDER_UNZIP_RECT,
            8.0,
            unzip_folder_bg,
            unzip_folder_border,
            2.0,
        );
        self.draw_svg_stroke(
            rt,
            brush,
            &self.geom_folder,
            (15.0, 57.0, 485.0, 398.0),
            centered_box(BTN_FOLDER_UNZIP_RECT, 26.0, 26.0, 0.0, -1.0),
            rgb(0xDDDDDD),
            42.0,
            &self.round_stroke,
        );
    }

    unsafe fn draw_checkboxes(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        for chk in &state.checkboxes {
            let checked = state.checkbox_checked(chk.id);
            let hovered = state.hover_target == chk.hit;

            let (fill, border) = match (checked, hovered) {
                (true, true) => (rgb(0x1A8AD4), rgb(0x1A8AD4)),
                (true, false) => (rgb(0x007ACC), rgb(0x007ACC)),
                (false, true) => (rgb(0x2E2E2E), rgb(0x007ACC)),
                (false, false) => (rgb(0x242424), rgb(0x4A4A4A)),
            };
            draw_rounded_box(rt, brush, chk.box_rect, 3.0, fill, border, 1.5);

            if checked {
                self.draw_svg_stroke(
                    rt,
                    brush,
                    &self.geom_checkbox_check,
                    (0.0, 0.0, 16.0, 16.0),
                    centered_box(chk.box_rect, 12.0, 12.0, 0.0, 0.0),
                    rgb(0xFFFFFF),
                    2.0,
                    &self.round_stroke,
                );
            }

            let text_rect = rect(chk.text_x, chk.rect.top, chk.rect.right + 4.0, chk.rect.bottom);
            draw_text_rect(rt, brush, &self.fmt_checkbox, chk.label, text_rect, rgb(0xCCCCCC));
        }
    }

    unsafe fn draw_bottom_bar(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        let cx = 42.0;
        let cy = 278.0;

        // Tracks
        brush.SetColor(&rgb(0x262626));
        rt.DrawEllipse(
            &D2D1_ELLIPSE {
                point: Vector2 { X: cx, Y: cy },
                radiusX: 19.8,
                radiusY: 19.8,
            },
            brush,
            4.4,
            None,
        );
        brush.SetColor(&rgb(0x241730));
        rt.DrawEllipse(
            &D2D1_ELLIPSE {
                point: Vector2 { X: cx, Y: cy },
                radiusX: 15.7,
                radiusY: 15.7,
            },
            brush,
            3.8,
            None,
        );

        let arc_alpha = (1.0 - state.badge_alpha).clamp(0.0, 1.0);
        if arc_alpha > 0.01 {
            let outer_color = if state.is_paused {
                rgba(0xE5A94C, arc_alpha)
            } else if state.current_is_zip {
                rgba(0x007ACC, arc_alpha)
            } else {
                rgba(0x28A745, arc_alpha)
            };
            self.draw_progress_arc(rt, brush, cx, cy, 19.8, 4.4, state.anim_byte_ratio, outer_color);
            self.draw_progress_arc(
                rt,
                brush,
                cx,
                cy,
                15.7,
                3.8,
                state.anim_file_ratio,
                rgba(0xB026FF, arc_alpha),
            );
        }

        if state.badge_alpha > 0.01 {
            let badge_color = if state.current_is_zip {
                rgba(0x007ACC, state.badge_alpha)
            } else {
                rgba(0x28A745, state.badge_alpha)
            };
            brush.SetColor(&badge_color);
            rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { X: cx, Y: cy },
                    radiusX: 14.0,
                    radiusY: 14.0,
                },
                brush,
            );
            self.draw_svg_stroke(
                rt,
                brush,
                &self.geom_badge_check,
                (0.0, 0.0, 12.0, 9.6),
                rect(cx - 6.0, cy - 4.8, cx + 6.0, cy + 4.8),
                rgba(0xFFFFFF, state.badge_alpha),
                2.2,
                &self.round_stroke,
            );
        }

        // Counter & summary text
        let update_visible = state.update_button_visible();
        if state.is_operation_running {
            let (pause_rect, cancel_rect) = operation_control_rects(update_visible);
            let max_text_right = pause_rect.left - 8.0;
            let mut top_x = 74.0;
            if !state.counter_text.is_empty() {
                let w = self.measure_text_width(&self.fmt_counter_compact, &state.counter_text);
                let col = if state.is_paused || state.is_cancelling {
                    rgb(0xE5A94C)
                } else {
                    rgb(0x61AFEF)
                };
                draw_text_rect(
                    rt,
                    brush,
                    &self.fmt_counter_compact,
                    &state.counter_text,
                    rect(top_x, 260.0, (top_x + w + 2.0).min(max_text_right), 278.0),
                    col,
                );
                top_x += w + 8.0;
            }
            if state.show_summary && !state.summary_bytes_text.is_empty() && top_x < max_text_right {
                draw_text_rect(
                    rt,
                    brush,
                    &self.fmt_counter_compact,
                    &state.summary_bytes_text,
                    rect(top_x, 260.0, max_text_right, 278.0),
                    rgb(0x61AFEF),
                );
            }

            let mut bot_x = 74.0;
            let status_prefix = if state.is_cancelling {
                Some("Cancelling…")
            } else if state.is_paused {
                Some("Paused")
            } else {
                None
            };
            if let Some(label) = status_prefix {
                let w = self.measure_text_width(&self.fmt_summary_compact, label);
                draw_text_rect(
                    rt,
                    brush,
                    &self.fmt_summary_compact,
                    label,
                    rect(bot_x, 278.0, (bot_x + w + 2.0).min(max_text_right), 296.0),
                    rgb(0xE5A94C),
                );
                bot_x += w + 6.0;
                if state.show_summary && !state.summary_files_text.is_empty() && bot_x < max_text_right {
                    let sep = "·";
                    let sw = self.measure_text_width(&self.fmt_summary_compact, sep);
                    draw_text_rect(
                        rt,
                        brush,
                        &self.fmt_summary_compact,
                        sep,
                        rect(bot_x, 278.0, (bot_x + sw + 2.0).min(max_text_right), 296.0),
                        rgb(0x777777),
                    );
                    bot_x += sw + 6.0;
                }
            }
            if state.show_summary && !state.summary_files_text.is_empty() && bot_x < max_text_right {
                draw_text_rect(
                    rt,
                    brush,
                    &self.fmt_summary_compact,
                    &state.summary_files_text,
                    rect(bot_x, 278.0, max_text_right, 296.0),
                    rgb(0xC084FC),
                );
            }

            self.draw_pause_button(rt, brush, state, pause_rect);
            self.draw_cancel_button(rt, brush, state, cancel_rect);
        } else {
            let mut text_x = 74.0;
            let max_text_right = if update_visible { 380.0 } else { 422.0 };
            if !state.counter_text.is_empty() {
                let w = self.measure_text_width(&self.fmt_counter, &state.counter_text);
                let r = rect(text_x, 260.0, (text_x + w + 2.0).min(max_text_right), 296.0);
                let col = if state.counter_text.starts_with("Cancelled") {
                    rgb(0xE5A94C)
                } else {
                    rgb(0x61AFEF)
                };
                draw_text_rect(rt, brush, &self.fmt_counter, &state.counter_text, r, col);
                text_x += w + 10.0;
            }
            if state.show_summary && text_x < max_text_right {
                if !state.summary_bytes_text.is_empty() {
                    let w = self.measure_text_width(&self.fmt_counter, &state.summary_bytes_text);
                    let r = rect(text_x, 260.0, (text_x + w + 2.0).min(max_text_right), 296.0);
                    draw_text_rect(
                        rt,
                        brush,
                        &self.fmt_counter,
                        &state.summary_bytes_text,
                        r,
                        rgb(0x61AFEF),
                    );
                    text_x += w + 6.0;
                }
                if !state.summary_files_text.is_empty() && text_x < max_text_right {
                    let r = rect(text_x, 260.0, max_text_right, 296.0);
                    draw_text_rect(
                        rt,
                        brush,
                        &self.fmt_counter,
                        &state.summary_files_text,
                        r,
                        rgb(0xC084FC),
                    );
                }
            }
        }

        // Utility buttons
        if update_visible {
            self.draw_update_button(rt, brush, state);
        }
        self.draw_settings_button(rt, brush, state);
        self.draw_unit_button(rt, brush, state);
        self.draw_admin_button(rt, brush, state);
        self.draw_aot_button(rt, brush, state);
        self.draw_exit_button(rt, brush, state);
    }

    unsafe fn draw_utility_bg(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
        target: HitTarget,
        r: D2D_RECT_F,
        interactive: bool,
    ) -> bool {
        let hovered = interactive && state.hover_target == target;
        let pressed = interactive && state.active_target == target;
        let (bg, border) = if pressed {
            (rgb(0x1E1E1E), rgb(0x007ACC))
        } else if hovered {
            (rgb(0x333333), rgb(0x555555))
        } else {
            (rgb(0x262626), rgb(0x3E3E3E))
        };
        draw_rounded_box(rt, brush, r, 7.0, bg, border, 1.0);
        hovered
    }

    unsafe fn draw_pause_button(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
        r: D2D_RECT_F,
    ) {
        let interactive = !state.is_cancelling;
        if state.is_paused {
            let hovered = interactive && state.hover_target == HitTarget::BtnPause;
            let pressed = interactive && state.active_target == HitTarget::BtnPause;
            let (bg, border, fg) = if !interactive {
                (rgb(0x202020), rgb(0x363636), rgba(0x888888, 0.5))
            } else if pressed {
                (rgb(0x231C11), rgb(0xF5C878), rgb(0xF5C878))
            } else if hovered {
                (rgb(0x3B2F1B), rgb(0xF5C878), rgb(0xFFD98A))
            } else {
                (rgb(0x2B2214), rgb(0xE5A94C), rgb(0xE5A94C))
            };
            draw_rounded_box(rt, brush, r, 7.0, bg, border, 1.0);
            self.draw_svg_fill(
                rt,
                brush,
                &self.geom_play,
                (0.0, 0.0, 24.0, 24.0),
                centered_box(r, 15.0, 15.0, 1.0, 0.0),
                fg,
            );
        } else {
            let hovered = self.draw_utility_bg(rt, brush, state, HitTarget::BtnPause, r, interactive);
            let fg = if !interactive {
                rgba(0x888888, 0.5)
            } else if hovered {
                rgb(0xFFFFFF)
            } else {
                rgb(0xDDDDDD)
            };
            self.draw_svg_stroke(
                rt,
                brush,
                &self.geom_pause,
                (0.0, 0.0, 24.0, 24.0),
                centered_box(r, 16.0, 16.0, 0.0, 0.0),
                fg,
                2.5,
                &self.round_stroke,
            );
        }
    }

    unsafe fn draw_cancel_button(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
        r: D2D_RECT_F,
    ) {
        let interactive = !state.is_cancelling;
        let hovered = interactive && state.hover_target == HitTarget::BtnCancel;
        let pressed = interactive && state.active_target == HitTarget::BtnCancel;
        let (bg, border, fg) = if !interactive {
            (rgb(0x202020), rgb(0x363636), rgba(0x888888, 0.5))
        } else if pressed {
            (rgb(0x2A1A1A), rgb(0xFF6B6B), rgb(0xFF8A8A))
        } else if hovered {
            (rgb(0x3A2020), rgb(0xFF6B6B), rgb(0xFF8A8A))
        } else {
            (rgb(0x262626), rgb(0x3E3E3E), rgb(0xDDDDDD))
        };
        draw_rounded_box(rt, brush, r, 7.0, bg, border, 1.0);
        self.draw_svg_stroke(
            rt,
            brush,
            &self.geom_cancel,
            (0.0, 0.0, 24.0, 24.0),
            centered_box(r, 16.0, 16.0, 0.0, 0.0),
            fg,
            2.3,
            &self.round_stroke,
        );
    }

    unsafe fn draw_update_button(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        let Some(upd) = &state.update_state else { return };
        let interactive = upd.status != UpdateStatus::Downloading;
        let hovered = self.draw_utility_bg(rt, brush, state, HitTarget::BtnUpdate, BTN_UPDATE_RECT, interactive);
        let fg = if hovered { rgb(0xFFFFFF) } else { rgb(0xDDDDDD) };

        match upd.status {
            UpdateStatus::Available => {
                let icon_box = centered_box(BTN_UPDATE_RECT, 16.0, 16.0, 0.0, 0.0);
                self.draw_svg_stroke(
                    rt,
                    brush,
                    &self.geom_update_arrow,
                    (0.0, 0.0, 24.0, 24.0),
                    icon_box,
                    fg,
                    2.0,
                    &self.round_stroke,
                );
                let dot_cx = icon_box.right - 1.0;
                let dot_cy = icon_box.top + 1.0;
                brush.SetColor(&if hovered { rgb(0x333333) } else { rgb(0x262626) });
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: dot_cx, Y: dot_cy },
                        radiusX: 5.0,
                        radiusY: 5.0,
                    },
                    brush,
                );
                brush.SetColor(&rgb(0xFFFFFF));
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: dot_cx, Y: dot_cy },
                        radiusX: 3.0,
                        radiusY: 3.0,
                    },
                    brush,
                );
            }
            UpdateStatus::Downloading => {
                let cx = (BTN_UPDATE_RECT.left + BTN_UPDATE_RECT.right) * 0.5;
                let cy = (BTN_UPDATE_RECT.top + BTN_UPDATE_RECT.bottom) * 0.5;
                brush.SetColor(&rgba(0xFFFFFF, 0.22));
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: cy },
                        radiusX: 12.0,
                        radiusY: 12.0,
                    },
                    brush,
                    1.5,
                    None,
                );
                let pct = upd.download_percent.unwrap_or(0).min(100) as f32 / 100.0;
                self.draw_progress_arc(rt, brush, cx, cy, 12.0, 1.5, pct, fg);
                self.draw_svg_stroke(
                    rt,
                    brush,
                    &self.geom_update_arrow,
                    (0.0, 0.0, 24.0, 24.0),
                    centered_box(BTN_UPDATE_RECT, 14.0, 14.0, 0.0, 0.0),
                    fg,
                    2.0,
                    &self.round_stroke,
                );
            }
            UpdateStatus::Downloaded => {
                let icon_box = centered_box(BTN_UPDATE_RECT, 16.0, 16.0, 0.0, 0.0);
                self.draw_svg_stroke(
                    rt,
                    brush,
                    &self.geom_update_restart_arc,
                    (0.0, 0.0, 24.0, 24.0),
                    icon_box,
                    fg,
                    2.0,
                    &self.round_stroke,
                );
                self.draw_svg_stroke(
                    rt,
                    brush,
                    &self.geom_update_restart_arrow,
                    (0.0, 0.0, 24.0, 24.0),
                    icon_box,
                    fg,
                    2.0,
                    &self.round_stroke,
                );
                let bx = icon_box.right - 2.0;
                let by = icon_box.bottom - 2.0;
                brush.SetColor(&rgb(0xEEEEEE));
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: bx, Y: by },
                        radiusX: 5.0,
                        radiusY: 5.0,
                    },
                    brush,
                );
                self.draw_svg_stroke(
                    rt,
                    brush,
                    &self.geom_update_check,
                    (0.0, 0.0, 24.0, 24.0),
                    rect(bx - 3.5, by - 3.5, bx + 3.5, by + 3.5),
                    rgb(0x262626),
                    3.0,
                    &self.round_stroke,
                );
            }
            _ => {}
        }
    }

    unsafe fn draw_settings_button(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        let hovered = self.draw_utility_bg(
            rt,
            brush,
            state,
            HitTarget::BtnSettings,
            BTN_SETTINGS_RECT,
            true,
        );
        let fg = if hovered { rgb(0xFFFFFF) } else { rgb(0xDDDDDD) };
        self.draw_svg_stroke(
            rt,
            brush,
            &self.geom_gear,
            (0.0, 0.0, 24.0, 24.0),
            centered_box(BTN_SETTINGS_RECT, 18.0, 18.0, 0.0, 0.0),
            fg,
            1.9,
            &self.round_stroke,
        );
    }

    unsafe fn draw_unit_button(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        let hovered = self.draw_utility_bg(rt, brush, state, HitTarget::BtnUnitMode, BTN_UNIT_MODE_RECT, true);
        let fg = if hovered { rgb(0xFFFFFF) } else { rgb(0xDDDDDD) };
        let (top_txt, bot_txt) = if state.settings.use_binary_units {
            ("MiB", "GiB")
        } else {
            ("MB", "GB")
        };

        let cx = (BTN_UNIT_MODE_RECT.left + BTN_UNIT_MODE_RECT.right) * 0.5;
        let cy = (BTN_UNIT_MODE_RECT.top + BTN_UNIT_MODE_RECT.bottom) * 0.5;
        draw_text_rect(
            rt,
            brush,
            &self.fmt_unit,
            top_txt,
            rect(BTN_UNIT_MODE_RECT.left, cy - 13.0, BTN_UNIT_MODE_RECT.right, cy - 1.0),
            fg,
        );
        draw_text_rect(
            rt,
            brush,
            &self.fmt_unit,
            bot_txt,
            rect(BTN_UNIT_MODE_RECT.left, cy + 1.0, BTN_UNIT_MODE_RECT.right, cy + 13.0),
            fg,
        );

        brush.SetColor(&if hovered { rgb(0xFFFFFF) } else { rgba(0xDDDDDD, 0.75) });
        rt.DrawLine(
            Vector2 { X: cx - 11.0, Y: cy },
            Vector2 { X: cx + 11.0, Y: cy },
            brush,
            1.2,
            None,
        );
    }

    unsafe fn draw_admin_button(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        let hovered = self.draw_utility_bg(
            rt,
            brush,
            state,
            HitTarget::BtnAdmin,
            BTN_ADMIN_RECT,
            !state.is_admin,
        );
        let icon_box = centered_box(BTN_ADMIN_RECT, 18.0, 18.0, 0.0, 0.0);
        if state.is_admin {
            self.draw_svg_fill(rt, brush, &self.geom_shield, (0.0, 0.0, 256.0, 256.0), icon_box, rgb(0xFFFFFF));
        } else {
            let stroke = if hovered { rgb(0xFFFFFF) } else { rgb(0x888888) };
            self.draw_svg_stroke(
                rt,
                brush,
                &self.geom_shield,
                (0.0, 0.0, 256.0, 256.0),
                icon_box,
                stroke,
                20.0,
                &self.round_join_stroke,
            );
        }
    }

    unsafe fn draw_aot_button(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        let hovered = self.draw_utility_bg(
            rt,
            brush,
            state,
            HitTarget::BtnAlwaysOnTop,
            BTN_ALWAYS_ON_TOP_RECT,
            true,
        );
        let alpha = if state.settings.always_on_top || hovered {
            1.0
        } else {
            0.55
        };
        let geom = if state.settings.always_on_top {
            &self.geom_thumbtack_on
        } else {
            &self.geom_thumbtack_off
        };
        self.draw_svg_fill(
            rt,
            brush,
            geom,
            (0.0, 0.0, 640.0, 640.0),
            centered_box(BTN_ALWAYS_ON_TOP_RECT, 20.0, 20.0, 0.0, 0.0),
            rgba(0xFFFFFF, alpha),
        );
    }

    unsafe fn draw_exit_button(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        let _ = self.draw_utility_bg(rt, brush, state, HitTarget::BtnExit, BTN_EXIT_RECT, true);
        self.draw_svg_fill(
            rt,
            brush,
            &self.geom_exit,
            (39.63, 25.89, 400.58, 386.27),
            centered_box(BTN_EXIT_RECT, 18.0, 18.0, -1.0, 0.0),
            rgb(0xFFFFFF),
        );
    }

    unsafe fn draw_queue_popup(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        let layout = state.compute_popup_layout();
        let alpha = state.popup_alpha;

        // Soft shadow approximation behind popup
        for i in 1..=3 {
            let spread = (i as f32) * 3.0;
            let s_rect = rect(
                layout.popup_rect.left - spread * 0.5,
                layout.popup_rect.top - spread * 0.2,
                layout.popup_rect.right + spread * 0.5,
                layout.popup_rect.bottom + spread * 1.2,
            );
            brush.SetColor(&rgba(0x000000, 0.18 * alpha));
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: s_rect,
                    radiusX: 10.0 + spread,
                    radiusY: 10.0 + spread,
                },
                brush,
            );
        }

        draw_rounded_box(
            rt,
            brush,
            layout.popup_rect,
            10.0,
            rgba(0x181818, alpha),
            rgba(0x383838, alpha),
            1.5,
        );

        if state.queue_items.is_empty() {
            draw_text_rect(
                rt,
                brush,
                &self.fmt_queue_empty,
                "No active operations in queue",
                layout.list_rect,
                rgba(0x666666, alpha),
            );
        } else {
            rt.PushAxisAlignedClip(&layout.list_rect, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            let col_gap = 16.0;
            let right_pad = 6.0;
            let inner_w = (layout.list_rect.right - layout.list_rect.left - right_pad - col_gap).max(100.0);
            let col_w = inner_w * 0.5;
            let row_h = 24.0;
            let row_gap = 6.0;

            for (idx, item) in state.queue_items.iter().enumerate() {
                let col = (idx % 2) as f32;
                let row = (idx / 2) as f32;
                let ix = layout.list_rect.left + col * (col_w + col_gap);
                let iy = layout.list_rect.top + row * (row_h + row_gap) - state.queue_scroll_y;
                if iy + row_h < layout.list_rect.top || iy > layout.list_rect.bottom {
                    continue;
                }
                let item_right = ix + col_w - 4.0;

                // Mini 20x20 ring or completed badge
                let rcx = ix + 10.0;
                let rcy = iy + 12.0;
                if item.completed {
                    let badge_col = if item.cancelled {
                        rgba(0x555555, alpha)
                    } else if item.success == Some(false) {
                        rgba(0xDC3545, alpha)
                    } else if item.is_zip {
                        rgba(0x007ACC, alpha)
                    } else {
                        rgba(0x28A745, alpha)
                    };
                    brush.SetColor(&badge_col);
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: rcx, Y: rcy },
                            radiusX: 10.0,
                            radiusY: 10.0,
                        },
                        brush,
                    );
                    let icon_geom = if item.cancelled {
                        &self.geom_queue_cancel
                    } else if item.success == Some(false) {
                        &self.geom_queue_err
                    } else {
                        &self.geom_queue_check
                    };
                    self.draw_svg_stroke(
                        rt,
                        brush,
                        icon_geom,
                        (0.0, 0.0, 20.0, 20.0),
                        rect(ix, iy + 2.0, ix + 20.0, iy + 22.0),
                        rgba(0xFFFFFF, alpha),
                        1.6,
                        &self.round_stroke,
                    );
                } else {
                    brush.SetColor(&rgba(0x262626, alpha));
                    rt.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: rcx, Y: rcy },
                            radiusX: 8.9,
                            radiusY: 8.9,
                        },
                        brush,
                        2.2,
                        None,
                    );
                    brush.SetColor(&rgba(0x241730, alpha));
                    rt.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: rcx, Y: rcy },
                            radiusX: 6.8,
                            radiusY: 6.8,
                        },
                        brush,
                        2.0,
                        None,
                    );
                    let outer_c = if state.is_paused {
                        rgba(0xE5A94C, alpha)
                    } else if item.is_zip {
                        rgba(0x007ACC, alpha)
                    } else {
                        rgba(0x28A745, alpha)
                    };
                    self.draw_progress_arc(rt, brush, rcx, rcy, 8.9, 2.2, item.anim_byte_ratio, outer_c);
                    self.draw_progress_arc(
                        rt,
                        brush,
                        rcx,
                        rcy,
                        6.8,
                        2.0,
                        item.anim_file_ratio,
                        rgba(0xB026FF, alpha),
                    );
                }

                // Stats text on right
                let (bytes_str, files_str) = if item.completed && !item.cancelled {
                    (
                        format_bytes(item.total_bytes, state.settings.use_binary_units),
                        format!("({})", item.total_files),
                    )
                } else {
                    let b = if item.total_bytes > 0 {
                        format!(
                            "{} / {}",
                            format_bytes(item.bytes_processed, state.settings.use_binary_units),
                            format_bytes(item.total_bytes, state.settings.use_binary_units)
                        )
                    } else {
                        String::new()
                    };
                    let f = if item.total_files > 0 {
                        format!("({}/{})", item.files_processed, item.total_files)
                    } else {
                        String::new()
                    };
                    (b, f)
                };

                let bw = if bytes_str.is_empty() {
                    0.0
                } else {
                    self.measure_text_width(&self.fmt_queue_stats, &bytes_str)
                };
                let fw = if files_str.is_empty() {
                    0.0
                } else {
                    self.measure_text_width(&self.fmt_queue_stats, &files_str)
                };
                let stats_gap = if !bytes_str.is_empty() && !files_str.is_empty() {
                    4.0
                } else {
                    0.0
                };
                let total_stats_w = bw + stats_gap + fw;
                let name_left = ix + 27.0;
                let name_right = (item_right - total_stats_w - if total_stats_w > 0.0 { 7.0 } else { 0.0 }).max(name_left);

                draw_text_rect(
                    rt,
                    brush,
                    &self.fmt_queue_name,
                    &item.name,
                    rect(name_left, iy, name_right, iy + row_h),
                    rgba(0xE0E0E0, alpha),
                );

                if !bytes_str.is_empty() {
                    let bx = item_right - total_stats_w;
                    draw_text_rect(
                        rt,
                        brush,
                        &self.fmt_queue_stats,
                        &bytes_str,
                        rect(bx, iy, bx + bw + 2.0, iy + row_h),
                        rgba(0x9E9E9E, alpha),
                    );
                }
                if !files_str.is_empty() {
                    let fx = item_right - fw;
                    draw_text_rect(
                        rt,
                        brush,
                        &self.fmt_queue_stats,
                        &files_str,
                        rect(fx, iy, fx + fw + 2.0, iy + row_h),
                        rgba(0xC084FC, alpha),
                    );
                }
            }
            rt.PopAxisAlignedClip();

            if layout.max_scroll > 0.0 {
                let thumb_col = if state.hover_target == HitTarget::QueueScrollbar || state.scroll_dragging {
                    rgba(0x666666, alpha)
                } else {
                    rgba(0x444444, alpha)
                };
                brush.SetColor(&thumb_col);
                rt.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: layout.scroll_thumb_rect,
                        radiusX: 2.5,
                        radiusY: 2.5,
                    },
                    brush,
                );
            }
        }

        // Footer separator & contents
        let sep_y = layout.footer_rect.top;
        brush.SetColor(&rgba(0x282828, alpha));
        rt.DrawLine(
            Vector2 {
                X: layout.footer_rect.left,
                Y: sep_y,
            },
            Vector2 {
                X: layout.footer_rect.right,
                Y: sep_y,
            },
            brush,
            1.0,
            None,
        );

        let count_str = format!("{} items", state.queue_items.len());
        draw_text_rect(
            rt,
            brush,
            &self.fmt_queue_footer,
            &count_str,
            rect(
                layout.footer_rect.left,
                layout.footer_rect.top + 6.0,
                layout.follow_rect.left - 8.0,
                layout.footer_rect.bottom,
            ),
            rgba(0x777777, alpha),
        );

        let follow_hover = state.hover_target == HitTarget::BtnFollow;
        let (f_bg, f_border, f_fg) = if state.follow_enabled {
            (rgba(0x152536, alpha), rgba(0x007ACC, alpha), rgba(0x38B6FF, alpha))
        } else if follow_hover {
            (rgba(0x262626, alpha), rgba(0x484848, alpha), rgba(0xCCCCCC, alpha))
        } else {
            (rgba(0x202020, alpha), rgba(0x363636, alpha), rgba(0x888888, alpha))
        };
        draw_rounded_box(rt, brush, layout.follow_rect, 5.0, f_bg, f_border, 1.0);

        let icon_x = layout.follow_rect.left + 8.0;
        let icon_cy = (layout.follow_rect.top + layout.follow_rect.bottom) * 0.5;
        let icon_rect = rect(icon_x, icon_cy - 6.0, icon_x + 12.0, icon_cy + 6.0);
        brush.SetColor(&f_fg);
        rt.FillEllipse(
            &D2D1_ELLIPSE {
                point: Vector2 {
                    X: icon_x + 6.0,
                    Y: icon_cy,
                },
                radiusX: 2.25,
                radiusY: 2.25,
            },
            brush,
        );
        self.draw_svg_stroke(
            rt,
            brush,
            &self.geom_follow,
            (0.0, 0.0, 16.0, 16.0),
            icon_rect,
            f_fg,
            1.6,
            &self.round_stroke,
        );
        draw_text_rect(
            rt,
            brush,
            &self.fmt_follow_btn,
            "Follow",
            rect(icon_x + 17.0, layout.follow_rect.top, layout.follow_rect.right - 4.0, layout.follow_rect.bottom),
            f_fg,
        );
    }

    unsafe fn draw_single_zip_modal(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        brush.SetColor(&rgba(0x000000, 0.65));
        rt.FillRectangle(&rect(0.0, 0.0, WINDOW_WIDTH, WINDOW_HEIGHT), brush);

        let (box_rect, input_rect, cancel_rect, submit_rect) =
            single_zip_modal_rects(state.single_zip_modal.show_validation_error);

        draw_rounded_box(rt, brush, box_rect, 8.0, rgb(0x1a1a1a), rgb(0x383838), 1.5);
        draw_text_rect(
            rt,
            brush,
            &self.fmt_modal_label,
            "Zip name",
            rect(box_rect.left + 16.0, box_rect.top + 16.0, box_rect.right - 16.0, box_rect.top + 38.0),
            rgb(0xEEEEEE),
        );

        // Border around the native Win32 EDIT control
        draw_rounded_box(rt, brush, input_rect, 4.0, rgb(0x242424), rgb(0x007ACC), 1.0);

        if state.single_zip_modal.show_validation_error {
            draw_text_rect(
                rt,
                brush,
                &self.fmt_modal_err,
                "Enter a valid archive name without invalid characters.",
                rect(box_rect.left + 16.0, input_rect.bottom + 8.0, box_rect.right - 16.0, input_rect.bottom + 26.0),
                rgb(0xFF6B6B),
            );
        }

        let cancel_bg = if state.hover_target == HitTarget::ModalCancel {
            rgb(0x333333)
        } else {
            rgb(0x282828)
        };
        let cancel_fg = if state.hover_target == HitTarget::ModalCancel {
            rgb(0xFFFFFF)
        } else {
            rgb(0xCCCCCC)
        };
        draw_rounded_box(rt, brush, cancel_rect, 4.0, cancel_bg, rgb(0x444444), 1.0);
        draw_text_rect(rt, brush, &self.fmt_modal_btn, "Cancel", cancel_rect, cancel_fg);

        let submit_bg = if state.hover_target == HitTarget::ModalSubmit {
            rgb(0x1A8AD4)
        } else {
            rgb(0x007ACC)
        };
        draw_rounded_box(rt, brush, submit_rect, 4.0, submit_bg, rgb(0x007ACC), 1.0);
        draw_text_rect(rt, brush, &self.fmt_modal_btn, "Create zip", submit_rect, rgb(0xFFFFFF));
    }

    unsafe fn draw_password_modal(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        brush.SetColor(&rgba(0x000000, 0.68));
        rt.FillRectangle(&rect(0.0, 0.0, WINDOW_WIDTH, WINDOW_HEIGHT), brush);

        let (box_rect, input_rect, cancel_rect, submit_rect) = password_modal_rects();
        draw_rounded_box(rt, brush, box_rect, 8.0, rgb(0x1a1a1a), rgb(0x3c3c3c), 1.5);

        let title = if state.password_modal.wrong_password {
            "Incorrect password — try again"
        } else {
            "Password required"
        };
        let title_col = if state.password_modal.wrong_password {
            rgb(0xFF6B6B)
        } else {
            rgb(0xEEEEEE)
        };
        draw_text_rect(
            rt,
            brush,
            &self.fmt_modal_label,
            title,
            rect(box_rect.left + 16.0, box_rect.top + 12.0, box_rect.right - 16.0, box_rect.top + 36.0),
            title_col,
        );
        draw_text_rect(
            rt,
            brush,
            &self.fmt_queue_name,
            &state.password_modal.subtitle,
            rect(box_rect.left + 16.0, box_rect.top + 34.0, box_rect.right - 16.0, box_rect.top + 52.0),
            rgb(0x8E8E8E),
        );

        let input_border = if state.password_modal.wrong_password {
            rgb(0xFF6B6B)
        } else {
            rgb(0x007ACC)
        };
        draw_rounded_box(rt, brush, input_rect, 4.0, rgb(0x242424), input_border, 1.2);

        let save_hov = state.hover_target == HitTarget::PasswordSavePass;
        let (s_fill, s_border) = match (state.password_modal.save_checked, save_hov) {
            (true, true) => (rgb(0x1A8AD4), rgb(0x1A8AD4)),
            (true, false) => (rgb(0x007ACC), rgb(0x007ACC)),
            (false, true) => (rgb(0x2E2E2E), rgb(0x007ACC)),
            (false, false) => (rgb(0x242424), rgb(0x4A4A4A)),
        };
        draw_rounded_box(rt, brush, state.password_modal.save_box_rect, 3.0, s_fill, s_border, 1.4);
        if state.password_modal.save_checked {
            self.draw_svg_stroke(
                rt,
                brush,
                &self.geom_checkbox_check,
                (0.0, 0.0, 16.0, 16.0),
                centered_box(state.password_modal.save_box_rect, 12.0, 12.0, 0.0, 0.0),
                rgb(0xFFFFFF),
                2.0,
                &self.round_stroke,
            );
        }
        draw_text_rect(
            rt,
            brush,
            &self.fmt_checkbox,
            "save pass",
            rect(
                state.password_modal.save_box_rect.right + 5.0,
                state.password_modal.save_full_rect.top,
                state.password_modal.save_full_rect.right + 4.0,
                state.password_modal.save_full_rect.bottom,
            ),
            rgb(0xCCCCCC),
        );

        let cancel_bg = if state.hover_target == HitTarget::PasswordCancel {
            rgb(0x333333)
        } else {
            rgb(0x262626)
        };
        let cancel_fg = if state.hover_target == HitTarget::PasswordCancel {
            rgb(0xFFFFFF)
        } else {
            rgb(0xCCCCCC)
        };
        draw_rounded_box(rt, brush, cancel_rect, 5.0, cancel_bg, rgb(0x444444), 1.0);
        draw_text_rect(rt, brush, &self.fmt_modal_btn, "Cancel", cancel_rect, cancel_fg);

        let submit_bg = if state.hover_target == HitTarget::PasswordSubmit {
            rgb(0x1A8AD4)
        } else {
            rgb(0x007ACC)
        };
        draw_rounded_box(rt, brush, submit_rect, 5.0, submit_bg, rgb(0x007ACC), 1.0);
        draw_text_rect(rt, brush, &self.fmt_modal_btn, "Unlock & unzip", submit_rect, rgb(0xFFFFFF));
    }

    unsafe fn draw_portable_modal(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &UiState,
    ) {
        brush.SetColor(&rgba(0x000000, 0.65));
        rt.FillRectangle(&rect(0.0, 0.0, WINDOW_WIDTH, WINDOW_HEIGHT), brush);

        let (box_rect, cancel_rect, confirm_rect) = portable_modal_rects();
        draw_rounded_box(rt, brush, box_rect, 8.0, rgb(0x1a1a1a), rgb(0x383838), 1.5);
        draw_text_rect(
            rt,
            brush,
            &self.fmt_modal_label,
            &state.portable_modal.title,
            rect(box_rect.left + 16.0, box_rect.top + 16.0, box_rect.right - 16.0, box_rect.top + 38.0),
            rgb(0xEEEEEE),
        );
        draw_text_rect(
            rt,
            brush,
            &self.fmt_modal_subtext,
            "Replaces this .exe and restarts.",
            rect(box_rect.left + 16.0, box_rect.top + 42.0, box_rect.right - 16.0, box_rect.top + 62.0),
            rgb(0xAAAAAA),
        );

        let cancel_bg = if state.hover_target == HitTarget::PortableCancel {
            rgb(0x333333)
        } else {
            rgb(0x282828)
        };
        let cancel_fg = if state.hover_target == HitTarget::PortableCancel {
            rgb(0xFFFFFF)
        } else {
            rgb(0xCCCCCC)
        };
        draw_rounded_box(rt, brush, cancel_rect, 4.0, cancel_bg, rgb(0x444444), 1.0);
        draw_text_rect(rt, brush, &self.fmt_modal_btn, "Cancel", cancel_rect, cancel_fg);

        let confirm_bg = if state.hover_target == HitTarget::PortableConfirm {
            rgb(0x1A8AD4)
        } else {
            rgb(0x007ACC)
        };
        draw_rounded_box(rt, brush, confirm_rect, 4.0, confirm_bg, rgb(0x007ACC), 1.0);
        draw_text_rect(rt, brush, &self.fmt_modal_btn, "Update", confirm_rect, rgb(0xFFFFFF));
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

        let Ok(geom) = self.d2d_factory.CreatePathGeometry() else { return };
        let Ok(sink) = geom.Open() else { return };
        sink.BeginFigure(Vector2 { X: sx, Y: sy }, D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: Vector2 { X: ex, Y: ey },
            size: windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_F {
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
        stroke_style: &ID2D1StrokeStyle,
    ) {
        let mut mat = viewbox_matrix(vb.0, vb.1, vb.2, vb.3, target);
        mat.M32 += chrome::TITLEBAR_HEIGHT;
        rt.SetTransform(&mat);
        brush.SetColor(&color);
        rt.DrawGeometry(geom, brush, stroke_width_vb, Some(stroke_style));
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
        let mut mat = viewbox_matrix(vb.0, vb.1, vb.2, vb.3, target);
        mat.M32 += chrome::TITLEBAR_HEIGHT;
        rt.SetTransform(&mat);
        brush.SetColor(&color);
        rt.FillGeometry(geom, brush, None);
        rt.SetTransform(&chrome::client_transform());
    }
}

fn centered_box(container: D2D_RECT_F, w: f32, h: f32, dx: f32, dy: f32) -> D2D_RECT_F {
    let cx = (container.left + container.right) * 0.5 + dx;
    let cy = (container.top + container.bottom) * 0.5 + dy;
    rect(cx - w * 0.5, cy - h * 0.5, cx + w * 0.5, cy + h * 0.5)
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
        windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
    );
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
    align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
    valign: windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT,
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
