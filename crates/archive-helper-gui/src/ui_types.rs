use std::collections::HashMap;
use std::time::Instant;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};

use crate::settings::AppSettings;
use crate::updater::UpdateStatePayload;

pub const WINDOW_WIDTH: f32 = 654.0;
pub const WINDOW_HEIGHT: f32 = 316.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitTarget {
    None,
    DropZip,
    BtnFolderZip,
    DropUnzip,
    BtnFolderUnzip,
    ChkDeleteZip,
    ChkFastZip,
    ChkPredictExt,
    ChkKeepMtimeZip,
    ChkSingleFolderZip,
    ChkDeleteUnzip,
    ChkFastUnzip,
    ChkKeepTopDir,
    ChkKeepMtimeUnzip,
    GlobalProgress,
    BtnPause,
    BtnCancel,
    BtnUpdate,
    BtnSettings,
    BtnUnitMode,
    BtnAdmin,
    BtnAlwaysOnTop,
    BtnExit,
    PopupQueue,
    BtnFollow,
    QueueScrollbar,
    ModalCancel,
    ModalSubmit,
    PortableCancel,
    PortableConfirm,
    PasswordSavePass,
    PasswordCancel,
    PasswordSubmit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragHighlight {
    None,
    DropZip,
    BtnFolderZip,
    DropUnzip,
    BtnFolderUnzip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckboxId {
    DeleteZip,
    FastZip,
    PredictExt,
    KeepMtimeZip,
    SingleFolderZip,
    DeleteUnzip,
    FastUnzip,
    KeepTopDir,
    KeepMtimeUnzip,
}

#[derive(Clone, Debug)]
pub struct CheckboxLayout {
    pub id: CheckboxId,
    pub hit: HitTarget,
    pub label: &'static str,
    pub rect: D2D_RECT_F,
    pub box_rect: D2D_RECT_F,
    pub text_x: f32,
}

#[derive(Clone, Debug)]
pub struct QueueItemState {
    pub id: String,
    pub name: String,
    pub total_bytes: u64,
    pub total_files: usize,
    pub bytes_processed: u64,
    pub files_processed: usize,
    pub completed: bool,
    pub success: Option<bool>,
    pub cancelled: bool,
    pub is_zip: bool,
    pub anim_byte_ratio: f32,
    pub anim_file_ratio: f32,
}

#[derive(Clone, Debug)]
pub struct PopupLayout {
    pub popup_rect: D2D_RECT_F,
    pub list_rect: D2D_RECT_F,
    pub footer_rect: D2D_RECT_F,
    pub follow_rect: D2D_RECT_F,
    pub scroll_track_rect: D2D_RECT_F,
    pub scroll_thumb_rect: D2D_RECT_F,
    pub max_scroll: f32,
}

#[derive(Clone, Debug)]
pub struct SingleZipModalState {
    pub visible: bool,
    pub pending_paths: Vec<String>,
    pub show_validation_error: bool,
}

#[derive(Clone, Debug)]
pub struct PortableModalState {
    pub visible: bool,
    pub title: String,
}

#[derive(Clone, Debug, Default)]
pub struct PasswordModalState {
    pub visible: bool,
    pub pending_paths: Vec<String>,
    pub subtitle: String,
    pub wrong_password: bool,
    pub save_checked: bool,
    pub save_full_rect: D2D_RECT_F,
    pub save_box_rect: D2D_RECT_F,
}

pub struct UiState {
    pub settings: AppSettings,
    pub is_admin: bool,
    pub custom_zip_dest: Option<String>,
    pub custom_unzip_dest: Option<String>,

    pub hover_target: HitTarget,
    pub active_target: HitTarget,
    pub drag_highlight: DragHighlight,

    pub is_operation_running: bool,
    pub is_paused: bool,
    pub is_cancelling: bool,
    pub current_is_zip: bool,
    pub queue_items: Vec<QueueItemState>,
    pub queue_index_by_id: HashMap<String, usize>,
    pub grand_total_bytes: u64,
    pub grand_total_files: usize,
    pub last_progress_total_bytes: u64,
    pub last_progress_total_files: u64,
    pub processed_bytes_all: u64,
    pub processed_files_all: usize,
    pub completed_items_count: usize,

    pub anim_byte_ratio: f32,
    pub anim_file_ratio: f32,
    pub target_byte_ratio: f32,
    pub target_file_ratio: f32,
    pub show_summary: bool,
    pub counter_text: String,
    pub summary_bytes_text: String,
    pub summary_files_text: String,

    pub badge_visible: bool,
    pub badge_alpha: f32,
    pub badge_hide_at: Option<Instant>,

    pub popup_open: bool,
    pub popup_pinned: bool,
    pub popup_alpha: f32,
    pub popup_close_at: Option<Instant>,
    pub follow_enabled: bool,
    pub queue_scroll_y: f32,
    pub queue_scroll_target_y: f32,
    pub last_auto_scroll_at: Option<Instant>,
    pub scroll_dragging: bool,
    pub scroll_drag_offset_y: f32,

    pub update_state: Option<UpdateStatePayload>,
    pub single_zip_modal: SingleZipModalState,
    pub portable_modal: PortableModalState,
    pub password_modal: PasswordModalState,

    pub checkboxes: Vec<CheckboxLayout>,
    pub last_tick: Instant,
}

impl UiState {
    pub fn new(settings: AppSettings, is_admin: bool) -> Self {
        Self {
            settings,
            is_admin,
            custom_zip_dest: None,
            custom_unzip_dest: None,
            hover_target: HitTarget::None,
            active_target: HitTarget::None,
            drag_highlight: DragHighlight::None,
            is_operation_running: false,
            is_paused: false,
            is_cancelling: false,
            current_is_zip: true,
            queue_items: Vec::new(),
            queue_index_by_id: HashMap::new(),
            grand_total_bytes: 0,
            grand_total_files: 0,
            last_progress_total_bytes: 0,
            last_progress_total_files: 0,
            processed_bytes_all: 0,
            processed_files_all: 0,
            completed_items_count: 0,
            anim_byte_ratio: 0.0,
            anim_file_ratio: 0.0,
            target_byte_ratio: 0.0,
            target_file_ratio: 0.0,
            show_summary: false,
            counter_text: String::new(),
            summary_bytes_text: String::new(),
            summary_files_text: String::new(),
            badge_visible: false,
            badge_alpha: 0.0,
            badge_hide_at: None,
            popup_open: false,
            popup_pinned: false,
            popup_alpha: 0.0,
            popup_close_at: None,
            follow_enabled: true,
            queue_scroll_y: 0.0,
            queue_scroll_target_y: 0.0,
            last_auto_scroll_at: None,
            scroll_dragging: false,
            scroll_drag_offset_y: 0.0,
            update_state: None,
            single_zip_modal: SingleZipModalState {
                visible: false,
                pending_paths: Vec::new(),
                show_validation_error: false,
            },
            portable_modal: PortableModalState {
                visible: false,
                title: "Update portable?".to_string(),
            },
            password_modal: PasswordModalState::default(),
            checkboxes: Vec::new(),
            last_tick: Instant::now(),
        }
    }

    pub fn checkbox_checked(&self, id: CheckboxId) -> bool {
        match id {
            CheckboxId::DeleteZip => self.settings.delete_zip,
            CheckboxId::FastZip => self.settings.fast_zip,
            CheckboxId::PredictExt => self.settings.predict_ext,
            CheckboxId::KeepMtimeZip => self.settings.keep_mtime_zip,
            CheckboxId::SingleFolderZip => self.settings.single_folder_zip,
            CheckboxId::DeleteUnzip => self.settings.delete_unzip,
            CheckboxId::FastUnzip => self.settings.fast_unzip,
            CheckboxId::KeepTopDir => self.settings.keep_top_dir,
            CheckboxId::KeepMtimeUnzip => self.settings.keep_mtime_unzip,
        }
    }

    pub fn toggle_checkbox(&mut self, id: CheckboxId) {
        match id {
            CheckboxId::DeleteZip => self.settings.delete_zip = !self.settings.delete_zip,
            CheckboxId::FastZip => self.settings.fast_zip = !self.settings.fast_zip,
            CheckboxId::PredictExt => self.settings.predict_ext = !self.settings.predict_ext,
            CheckboxId::KeepMtimeZip => self.settings.keep_mtime_zip = !self.settings.keep_mtime_zip,
            CheckboxId::SingleFolderZip => {
                self.settings.single_folder_zip = !self.settings.single_folder_zip
            }
            CheckboxId::DeleteUnzip => self.settings.delete_unzip = !self.settings.delete_unzip,
            CheckboxId::FastUnzip => self.settings.fast_unzip = !self.settings.fast_unzip,
            CheckboxId::KeepTopDir => self.settings.keep_top_dir = !self.settings.keep_top_dir,
            CheckboxId::KeepMtimeUnzip => {
                self.settings.keep_mtime_unzip = !self.settings.keep_mtime_unzip
            }
        }
        self.settings.save();
    }

    pub fn update_button_visible(&self) -> bool {
        self.update_state.as_ref().is_some_and(|u| {
            matches!(
                u.status,
                crate::updater::UpdateStatus::Available
                    | crate::updater::UpdateStatus::Downloading
                    | crate::updater::UpdateStatus::Downloaded
            )
        })
    }

    pub fn compute_popup_layout(&self) -> PopupLayout {
        let popup_left = 20.0;
        let popup_right = 634.0;
        let popup_bottom = 252.0;
        let pad_top = 10.0;
        let pad_bottom = 8.0;
        let pad_h = 12.0;
        let footer_h = 26.0;
        let footer_gap = 7.0;

        let content_height = if self.queue_items.is_empty() {
            64.0
        } else {
            let rows = self.queue_items.len().div_ceil(2);
            (rows as f32) * 24.0 + (rows.saturating_sub(1) as f32) * 6.0
        };

        let list_height = content_height.min(160.0);
        let popup_height = (pad_top + list_height + footer_gap + footer_h + pad_bottom).min(220.0);
        let popup_top = popup_bottom - popup_height;

        let popup_rect = rect(popup_left, popup_top, popup_right, popup_bottom);
        let list_rect = rect(
            popup_left + pad_h,
            popup_top + pad_top,
            popup_right - pad_h,
            popup_top + pad_top + list_height,
        );
        let footer_rect = rect(
            popup_left + pad_h,
            popup_bottom - pad_bottom - footer_h,
            popup_right - pad_h,
            popup_bottom - pad_bottom,
        );
        let follow_rect = rect(
            footer_rect.right - 64.0,
            footer_rect.bottom - 20.0,
            footer_rect.right,
            footer_rect.bottom,
        );

        let max_scroll = (content_height - list_height).max(0.0);
        let scroll_track_rect = rect(list_rect.right - 5.0, list_rect.top, list_rect.right, list_rect.bottom);
        let scroll_thumb_rect = if max_scroll > 0.0 {
            let thumb_h = ((list_height / content_height) * list_height).max(20.0);
            let frac = (self.queue_scroll_y / max_scroll).clamp(0.0, 1.0);
            let thumb_top = list_rect.top + frac * (list_height - thumb_h);
            rect(scroll_track_rect.left, thumb_top, scroll_track_rect.right, thumb_top + thumb_h)
        } else {
            rect(0.0, 0.0, 0.0, 0.0)
        };

        PopupLayout {
            popup_rect,
            list_rect,
            footer_rect,
            follow_rect,
            scroll_track_rect,
            scroll_thumb_rect,
            max_scroll,
        }
    }
}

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

pub const fn rgb(hex: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xFF) as f32 / 255.0,
        g: ((hex >> 8) & 0xFF) as f32 / 255.0,
        b: (hex & 0xFF) as f32 / 255.0,
        a: 1.0,
    }
}

pub const fn rgba(hex: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xFF) as f32 / 255.0,
        g: ((hex >> 8) & 0xFF) as f32 / 255.0,
        b: (hex & 0xFF) as f32 / 255.0,
        a,
    }
}

pub const DROP_ZIP_RECT: D2D_RECT_F = rect(20.0, 20.0, 318.0, 198.0);
pub const BTN_FOLDER_ZIP_RECT: D2D_RECT_F = rect(258.0, 32.0, 306.0, 80.0);
pub const DROP_UNZIP_RECT: D2D_RECT_F = rect(336.0, 20.0, 634.0, 198.0);
pub const BTN_FOLDER_UNZIP_RECT: D2D_RECT_F = rect(348.0, 32.0, 396.0, 80.0);

pub const GLOBAL_PROGRESS_RECT: D2D_RECT_F = rect(20.0, 256.0, 64.0, 300.0);

pub const BTN_EXIT_RECT: D2D_RECT_F = rect(598.0, 260.0, 634.0, 296.0);
pub const BTN_ALWAYS_ON_TOP_RECT: D2D_RECT_F = rect(556.0, 260.0, 592.0, 296.0);
pub const BTN_ADMIN_RECT: D2D_RECT_F = rect(514.0, 260.0, 550.0, 296.0);
pub const BTN_UNIT_MODE_RECT: D2D_RECT_F = rect(472.0, 260.0, 508.0, 296.0);
pub const BTN_SETTINGS_RECT: D2D_RECT_F = rect(430.0, 260.0, 466.0, 296.0);
pub const BTN_UPDATE_RECT: D2D_RECT_F = rect(388.0, 260.0, 424.0, 296.0);

/// Returns `(pause_rect, cancel_rect)` for the bottom bar controls shown while an operation runs.
pub fn operation_control_rects(update_visible: bool) -> (D2D_RECT_F, D2D_RECT_F) {
    let right_anchor = if update_visible {
        BTN_UPDATE_RECT.left - 6.0
    } else {
        BTN_SETTINGS_RECT.left - 6.0
    };
    let cancel_rect = rect(right_anchor - 36.0, 260.0, right_anchor, 296.0);
    let pause_right = cancel_rect.left - 6.0;
    let pause_rect = rect(pause_right - 36.0, 260.0, pause_right, 296.0);
    (pause_rect, cancel_rect)
}

pub fn single_zip_modal_rects(show_error: bool) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
    let w = 360.0;
    let h = if show_error { 164.0 } else { 142.0 };
    let left = (WINDOW_WIDTH - w) * 0.5;
    let top = (WINDOW_HEIGHT - h) * 0.5;
    let box_rect = rect(left, top, left + w, top + h);
    let input_rect = rect(left + 16.0, top + 44.0, left + w - 16.0, top + 76.0);
    let submit_rect = rect(left + w - 16.0 - 86.0, top + h - 16.0 - 27.0, left + w - 16.0, top + h - 16.0);
    let cancel_rect = rect(submit_rect.left - 8.0 - 66.0, submit_rect.top, submit_rect.left - 8.0, submit_rect.bottom);
    (box_rect, input_rect, cancel_rect, submit_rect)
}

pub fn portable_modal_rects() -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
    let w = 280.0;
    let h = 112.0;
    let left = (WINDOW_WIDTH - w) * 0.5;
    let top = (WINDOW_HEIGHT - h) * 0.5;
    let box_rect = rect(left, top, left + w, top + h);
    let confirm_rect = rect(left + w - 16.0 - 68.0, top + h - 16.0 - 27.0, left + w - 16.0, top + h - 16.0);
    let cancel_rect = rect(confirm_rect.left - 8.0 - 66.0, confirm_rect.top, confirm_rect.left - 8.0, confirm_rect.bottom);
    (box_rect, cancel_rect, confirm_rect)
}

pub fn password_modal_rects() -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
    let w = 340.0;
    let h = 152.0;
    let left = (WINDOW_WIDTH - w) * 0.5;
    let top = (WINDOW_HEIGHT - h) * 0.5;
    let box_rect = rect(left, top, left + w, top + h);
    let input_rect = rect(left + 16.0, top + 56.0, left + w - 16.0, top + 86.0);
    let submit_rect = rect(
        left + w - 16.0 - 110.0,
        top + h - 16.0 - 28.0,
        left + w - 16.0,
        top + h - 16.0,
    );
    let cancel_rect = rect(
        submit_rect.left - 8.0 - 68.0,
        submit_rect.top,
        submit_rect.left - 8.0,
        submit_rect.bottom,
    );
    (box_rect, input_rect, cancel_rect, submit_rect)
}

pub fn format_bytes(bytes: u64, use_binary: bool) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    let k: f64 = if use_binary { 1024.0 } else { 1000.0 };
    let sizes = if use_binary {
        ["B", "KiB", "MiB", "GiB", "TiB"]
    } else {
        ["B", "KB", "MB", "GB", "TB"]
    };
    let b = bytes as f64;
    let i = ((b.ln() / k.ln()).floor() as usize).min(sizes.len() - 1);
    let val = b / k.powi(i as i32);
    let rounded = (val * 100.0).round() / 100.0;
    let s = format!("{rounded:.2}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    format!("{trimmed} {}", sizes[i])
}
