use std::cell::RefCell;
use windows::Win32::Foundation::{HWND, POINT, POINTL};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows_core::{implement, Ref, Result};

use crate::batch::{AppEvent, EventSink};

#[implement(IDropTarget)]
pub struct NativeDropTarget {
    hwnd: HWND,
    sink: EventSink,
    cached_paths: RefCell<Vec<String>>,
}

impl NativeDropTarget {
    pub fn new(hwnd: HWND, sink: EventSink) -> Self {
        Self {
            hwnd,
            sink,
            cached_paths: RefCell::new(Vec::new()),
        }
    }

    fn screen_to_dip(&self, pt: &POINTL) -> (f32, f32) {
        let mut client_pt = POINT { x: pt.x, y: pt.y };
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut client_pt);
            let dpi = GetDpiForWindow(self.hwnd);
            let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
            (
                client_pt.x as f32 / scale,
                client_pt.y as f32 / scale - crate::chrome::TITLEBAR_HEIGHT,
            )
        }
    }

    fn extract_hdrop(data_obj: &Option<&IDataObject>) -> Vec<String> {
        let Some(obj) = data_obj else {
            return Vec::new();
        };
        let format = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        unsafe {
            let Ok(mut medium) = obj.GetData(&format) else {
                return Vec::new();
            };
            let hdrop = HDROP(medium.u.hGlobal.0);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            let mut paths = Vec::with_capacity(count as usize);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len == 0 {
                    continue;
                }
                let mut buf = vec![0u16; (len + 1) as usize];
                let copied = DragQueryFileW(hdrop, i, Some(&mut buf));
                if copied > 0 {
                    paths.push(String::from_utf16_lossy(&buf[..copied as usize]));
                }
            }
            windows::Win32::System::Ole::ReleaseStgMedium(&mut medium);
            paths
        }
    }
}

impl IDropTarget_Impl for NativeDropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: Ref<IDataObject>,
        _grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        let paths = NativeDropTarget::extract_hdrop(&pdataobj.as_ref());
        let has_files = !paths.is_empty();
        *self.cached_paths.borrow_mut() = paths.clone();
        unsafe {
            if !pdweffect.is_null() {
                *pdweffect = if has_files { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
            }
        }
        if has_files {
            let (x, y) = self.screen_to_dip(pt);
            (self.sink)(AppEvent::DragEnter { paths, x, y });
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        let has_files = !self.cached_paths.borrow().is_empty();
        unsafe {
            if !pdweffect.is_null() {
                *pdweffect = if has_files { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
            }
        }
        if has_files {
            let (x, y) = self.screen_to_dip(pt);
            (self.sink)(AppEvent::DragOver { x, y });
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.cached_paths.borrow_mut().clear();
        (self.sink)(AppEvent::DragLeave);
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: Ref<IDataObject>,
        _grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        let mut paths = NativeDropTarget::extract_hdrop(&pdataobj.as_ref());
        if paths.is_empty() {
            paths = self.cached_paths.borrow().clone();
        }
        self.cached_paths.borrow_mut().clear();
        unsafe {
            if !pdweffect.is_null() {
                *pdweffect = if paths.is_empty() {
                    DROPEFFECT_NONE
                } else {
                    DROPEFFECT_COPY
                };
            }
        }
        if !paths.is_empty() {
            let (x, y) = self.screen_to_dip(pt);
            (self.sink)(AppEvent::DragDrop { paths, x, y });
        } else {
            (self.sink)(AppEvent::DragLeave);
        }
        Ok(())
    }
}
