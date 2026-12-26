use std::sync::OnceLock;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    ITaskbarList3, TaskbarList, TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL,
    TBPF_PAUSED, TBPFLAG,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, RegisterWindowMessageW, MSGFLT_ALLOW,
};
use windows_core::w;

pub const PROGRESS_TOTAL: u64 = 1000;

fn button_created_msg_id() -> u32 {
    static MSG_ID: OnceLock<u32> = OnceLock::new();
    *MSG_ID.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarButtonCreated")) })
}

/// Returns `true` if `msg` is the `TaskbarButtonCreated` registered window message.
/// Safe to call from window procedures without borrowing any `RefCell`.
pub fn is_button_created_message(msg: u32) -> bool {
    let id = button_created_msg_id();
    id != 0 && msg == id
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskbarState {
    None,
    Indeterminate,
    Normal(u64),
    Paused(u64),
    Error(u64),
}

impl TaskbarState {
    pub fn from_ratio(ratio: f32) -> Self {
        Self::Normal(ratio_to_permille(ratio))
    }

    fn tbp_flag(self) -> TBPFLAG {
        match self {
            Self::None => TBPF_NOPROGRESS,
            Self::Indeterminate => TBPF_INDETERMINATE,
            Self::Normal(_) => TBPF_NORMAL,
            Self::Paused(_) => TBPF_PAUSED,
            Self::Error(_) => TBPF_ERROR,
        }
    }

    fn progress_value(self) -> Option<u64> {
        match self {
            Self::Normal(v) | Self::Paused(v) | Self::Error(v) => Some(v.min(PROGRESS_TOTAL)),
            Self::None | Self::Indeterminate => None,
        }
    }
}

pub fn ratio_to_permille(ratio: f32) -> u64 {
    if !ratio.is_finite() {
        return 0;
    }
    (ratio.clamp(0.0, 1.0) * PROGRESS_TOTAL as f32).round() as u64
}

pub struct PendingTaskbarSync {
    hwnd: HWND,
    taskbar: Option<ITaskbarList3>,
    create_new: bool,
    target: TaskbarState,
    prev_applied: Option<TaskbarState>,
}

pub struct CompletedTaskbarSync {
    taskbar: Option<ITaskbarList3>,
    target: TaskbarState,
    applied: Option<TaskbarState>,
}

impl PendingTaskbarSync {
    /// Runs COM / shell IPC calls outside any `RefCell` borrow to prevent re-entrancy panics.
    pub fn run(self) -> CompletedTaskbarSync {
        let taskbar = if self.create_new {
            create_taskbar_list()
        } else {
            self.taskbar
        };
        let mut applied = if self.create_new {
            None
        } else {
            self.prev_applied
        };

        if let Some(ref tb) = taskbar {
            let need_state =
                self.create_new || applied.map(TaskbarState::tbp_flag) != Some(self.target.tbp_flag());
            let state_ok = if need_state {
                unsafe { tb.SetProgressState(self.hwnd, self.target.tbp_flag()).is_ok() }
            } else {
                true
            };
            let val_ok = if let Some(v) = self.target.progress_value() {
                unsafe { tb.SetProgressValue(self.hwnd, v, PROGRESS_TOTAL).is_ok() }
            } else {
                true
            };
            if state_ok && val_ok {
                applied = Some(self.target);
            }
        }

        CompletedTaskbarSync {
            taskbar,
            target: self.target,
            applied,
        }
    }
}

pub struct TaskbarProgress {
    hwnd: HWND,
    button_created_msg: u32,
    taskbar: Option<ITaskbarList3>,
    desired: TaskbarState,
    applied: Option<TaskbarState>,
    needs_reinit: bool,
    in_flight: bool,
}

impl TaskbarProgress {
    pub fn new(hwnd: HWND) -> Self {
        let button_created_msg = button_created_msg_id();
        if button_created_msg != 0 {
            // Allow TaskbarButtonCreated through UIPI when running elevated (Admin mode).
            unsafe {
                let _ = ChangeWindowMessageFilterEx(hwnd, button_created_msg, MSGFLT_ALLOW, None);
            }
        }
        Self {
            hwnd,
            button_created_msg,
            taskbar: None,
            desired: TaskbarState::None,
            applied: None,
            needs_reinit: false,
            in_flight: false,
        }
    }

    pub fn is_button_created_msg(&self, msg: u32) -> bool {
        self.button_created_msg != 0 && msg == self.button_created_msg
    }

    /// Marks the taskbar interface for (re-)initialization on `TaskbarButtonCreated`
    /// (also sent after `explorer.exe` restarts). Returns `true` if `msg` matched.
    pub fn handle_button_created_msg(&mut self, msg: u32) -> bool {
        if !self.is_button_created_msg(msg) {
            return false;
        }
        self.needs_reinit = true;
        self.applied = None;
        true
    }

    pub fn set_state(&mut self, state: TaskbarState) {
        self.desired = state;
    }

    pub fn clear(&mut self) {
        self.desired = TaskbarState::None;
    }

    #[cfg(test)]
    pub fn desired_state(&self) -> TaskbarState {
        self.desired
    }

    pub fn begin_sync(&mut self) -> Option<PendingTaskbarSync> {
        if self.in_flight {
            return None;
        }
        if !self.needs_reinit && (self.taskbar.is_none() || self.applied == Some(self.desired)) {
            return None;
        }
        let create_new = self.needs_reinit;
        self.needs_reinit = false;
        self.in_flight = true;
        Some(PendingTaskbarSync {
            hwnd: self.hwnd,
            taskbar: if create_new {
                self.taskbar = None;
                None
            } else {
                self.taskbar.take()
            },
            create_new,
            target: self.desired,
            prev_applied: self.applied,
        })
    }

    /// Restores the COM interface after `PendingTaskbarSync::run`.
    /// Returns `true` only if new state or a reinit request arrived while the sync was in flight.
    pub fn finish_sync(&mut self, done: CompletedTaskbarSync) -> bool {
        self.in_flight = false;
        self.taskbar = done.taskbar;
        self.applied = done.applied;
        self.needs_reinit || (self.desired != done.target && self.taskbar.is_some())
    }
}

fn create_taskbar_list() -> Option<ITaskbarList3> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let list: ITaskbarList3 =
            CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok()?;
        list.HrInit().ok()?;
        Some(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ratio_to_permille_clamps_and_handles_non_finite() {
        assert_eq!(ratio_to_permille(0.0), 0);
        assert_eq!(ratio_to_permille(0.5), 500);
        assert_eq!(ratio_to_permille(0.1234), 123);
        assert_eq!(ratio_to_permille(1.0), PROGRESS_TOTAL);
        assert_eq!(ratio_to_permille(-0.25), 0);
        assert_eq!(ratio_to_permille(1.75), PROGRESS_TOTAL);
        assert_eq!(ratio_to_permille(f32::NAN), 0);
        assert_eq!(ratio_to_permille(f32::INFINITY), 0);
        assert_eq!(ratio_to_permille(f32::NEG_INFINITY), 0);
    }

    #[test]
    fn test_taskbar_state_flags_and_values() {
        assert_eq!(TaskbarState::None.tbp_flag(), TBPF_NOPROGRESS);
        assert_eq!(TaskbarState::None.progress_value(), None);

        assert_eq!(TaskbarState::Indeterminate.tbp_flag(), TBPF_INDETERMINATE);
        assert_eq!(TaskbarState::Indeterminate.progress_value(), None);

        assert_eq!(TaskbarState::from_ratio(0.42), TaskbarState::Normal(420));
        assert_eq!(TaskbarState::Normal(420).tbp_flag(), TBPF_NORMAL);
        assert_eq!(TaskbarState::Normal(420).progress_value(), Some(420));
        assert_eq!(TaskbarState::Normal(9999).progress_value(), Some(PROGRESS_TOTAL));

        assert_eq!(TaskbarState::Paused(300).tbp_flag(), TBPF_PAUSED);
        assert_eq!(TaskbarState::Paused(300).progress_value(), Some(300));

        assert_eq!(TaskbarState::Error(1000).tbp_flag(), TBPF_ERROR);
        assert_eq!(TaskbarState::Error(1000).progress_value(), Some(1000));
    }

    #[test]
    fn test_begin_sync_waits_for_button_created_and_prevents_spin_on_failure() {
        let mut tb = TaskbarProgress::new(HWND::default());
        assert_eq!(tb.desired_state(), TaskbarState::None);
        tb.set_state(TaskbarState::Normal(250));
        assert!(tb.begin_sync().is_none(), "must wait for TaskbarButtonCreated");

        let msg = tb.button_created_msg;
        assert_ne!(msg, 0);
        assert!(tb.handle_button_created_msg(msg));
        let pending = tb.begin_sync().expect("should schedule reinit");
        assert!(pending.create_new);
        assert_eq!(pending.target, TaskbarState::Normal(250));
        assert!(tb.begin_sync().is_none(), "must not overlap while in flight");

        let needs_retry = tb.finish_sync(CompletedTaskbarSync {
            taskbar: None,
            target: pending.target,
            applied: None,
        });
        assert!(!needs_retry, "must not spin when CoCreateInstance fails");
        assert!(tb.begin_sync().is_none());
    }
}
