//! Adapted from NVIDIA NOCA platforms/windows/{native,visual}.py (Apache-2.0).
//! Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
//! Rust changes: bounded snapshots and same-account windows. See third_party/noca.
use super::screen;
use crate::{
    Display, PlatformError, Scene, Window,
    input::{Point, Rect},
};
use PlatformError::{SessionUnavailable, TargetChanged};
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    Security::*,
    System::Threading::*,
    UI::{HiDpi::*, WindowsAndMessaging::*},
};

pub(super) struct Dpi(DPI_AWARENESS_CONTEXT);
impl Dpi {
    pub(super) fn enter() -> Result<Self, PlatformError> {
        if !screen::interactive() {
            return Err(SessionUnavailable);
        }
        // SAFETY: the previous per-thread setting is restored on every exit.
        let old =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if old.is_null() {
            Err(SessionUnavailable)
        } else {
            Ok(Self(old))
        }
    }
}
impl Drop for Dpi {
    fn drop(&mut self) {
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}
fn rect(r: RECT) -> Option<Rect> {
    let width = r.right.checked_sub(r.left)?;
    let height = r.bottom.checked_sub(r.top)?;
    (width > 0 && height > 0).then_some(Rect {
        x: r.left,
        y: r.top,
        width,
        height,
    })
}
pub(super) fn bounds() -> Result<Rect, PlatformError> {
    unsafe {
        let r = Rect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        };
        if r.width <= 0 || r.height <= 0 {
            Err(SessionUnavailable)
        } else {
            Ok(r)
        }
    }
}
unsafe extern "system" fn monitor(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> i32 {
    // SAFETY: enumeration is synchronous. The callback receives our live Vec.
    unsafe {
        let displays = &mut *(data as *mut Vec<Display>);
        let mut m = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (mut x, mut y) = (0, 0);
        if GetMonitorInfoW(h, &mut m) == 0
            || GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut x, &mut y) != 0
        {
            return 0;
        }
        let Some(bounds) = rect(m.rcMonitor) else {
            return 0;
        };
        displays.push(Display {
            bounds,
            primary: m.dwFlags & MONITORINFOF_PRIMARY != 0,
            dpi: x,
        });
        1
    }
}
fn user_token(process: HANDLE, buf: &mut [u64; 128]) -> Option<PSID> {
    // SAFETY: TOKEN_USER and SID reside in the caller's aligned storage.
    unsafe {
        let mut raw = null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut raw) == 0 {
            return None;
        }
        let token = OwnedHandle::from_raw_handle(raw);
        let mut size = 0;
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            size_of_val(buf) as u32,
            &mut size,
        ) == 0
        {
            return None;
        }
        Some((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}
pub(super) fn snapshot(hwnd: HWND) -> Option<Window> {
    // SAFETY: each OS call checks the live HWND and the query-only process
    // handle stays open through the creation-time and path queries.
    unsafe {
        if hwnd.is_null() || IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return None;
        }
        let mut pid = 0;
        let mut r = RECT::default();
        if GetWindowThreadProcessId(hwnd, &mut pid) == 0 || GetWindowRect(hwnd, &mut r) == 0 {
            return None;
        }
        let raw = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if raw.is_null() {
            return None;
        }
        let _process = OwnedHandle::from_raw_handle(raw);
        let (mut a, mut b) = ([0u64; 128], [0u64; 128]);
        if EqualSid(
            user_token(raw, &mut a)?,
            user_token(GetCurrentProcess(), &mut b)?,
        ) == 0
        {
            return None;
        }
        let mut created = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if GetProcessTimes(raw, &mut created, &mut exit, &mut kernel, &mut user) == 0 {
            return None;
        }
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        if QueryFullProcessImageNameW(raw, 0, path.as_mut_ptr(), &mut len) == 0 {
            return None;
        }
        let mut title = [0u16; 256];
        let n = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
        let mut class = [0u16; 64];
        let count = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
        let kind = match String::from_utf16_lossy(&class[..count as usize]).as_str() {
            "#32770" => "dialog",
            "#32768" => "menu",
            _ if !GetWindow(hwnd, GW_OWNER).is_null() => "popup",
            _ => "window",
        };
        Some(Window {
            kind,
            native: hwnd as usize,
            pid,
            created: ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64,
            executable: String::from_utf16(&path[..len as usize]).ok()?,
            bounds: rect(r)?,
            title: String::from_utf16_lossy(&title[..n as usize]),
            focused: GetForegroundWindow() == hwnd,
            dpi: GetDpiForWindow(hwnd),
        })
    }
}
unsafe extern "system" fn enumerate(hwnd: HWND, data: LPARAM) -> i32 {
    // SAFETY: the vector is borrowed only for this synchronous callback.
    let windows = unsafe { &mut *(data as *mut Vec<Window>) };
    if windows.len() < 256
        && let Some(w) = snapshot(hwnd)
    {
        windows.push(w)
    }
    1
}
pub fn scene() -> Result<Scene, PlatformError> {
    let _dpi = Dpi::enter()?;
    let mut displays = Vec::<Display>::new();
    let mut windows = Vec::<Window>::new();
    let mut pos = POINT::default();
    unsafe {
        if EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(monitor),
            (&mut displays as *mut Vec<Display>) as isize,
        ) == 0
            || displays.is_empty()
            || EnumWindows(Some(enumerate), (&mut windows as *mut Vec<Window>) as isize) == 0
            || GetCursorPos(&mut pos) == 0
        {
            return Err(SessionUnavailable);
        }
    }
    Ok(Scene {
        desktop: bounds()?,
        cursor: Point { x: pos.x, y: pos.y },
        displays,
        windows,
    })
}
pub fn capture(
    rect: Rect,
    options: crate::CaptureOptions,
) -> Result<crate::Rendered, PlatformError> {
    let _dpi = Dpi::enter()?;
    if bounds()?.intersect(rect) != Some(rect) {
        return Err(TargetChanged);
    }
    screen::capture_rect(Some(rect), options)
}
pub fn focus(w: &Window) -> Result<(), PlatformError> {
    let _dpi = Dpi::enter()?;
    let hwnd = w.native as HWND;
    if snapshot(hwnd).as_ref() != Some(w) {
        return Err(TargetChanged);
    }
    if unsafe { SetForegroundWindow(hwnd) == 0 || GetForegroundWindow() != hwnd } {
        return Err(TargetChanged);
    }
    Ok(())
}
