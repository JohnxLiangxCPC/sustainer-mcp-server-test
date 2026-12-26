use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::atomic::{AtomicBool, Ordering};

pub use native::Tray;

#[cfg(windows)]
mod native {
    use super::*;
    use std::sync::atomic::AtomicU32;
    use windows_sys::Win32::{
        Foundation::*,
        UI::{Shell::*, WindowsAndMessaging::*},
    };
    const SIGNAL: u32 = WM_APP + 91;
    const ID: usize = 91;
    static READY: AtomicBool = AtomicBool::new(false);
    static CREATED: AtomicU32 = AtomicU32::new(0);

    fn icon(hwnd: HWND) -> NOTIFYICONDATAW {
        // SAFETY: called only with the live eframe window, on the UI thread.
        // The icon is owned by the window or shared by the system.
        let mut handle = unsafe { SendMessageW(hwnd, WM_GETICON, ICON_SMALL as usize, 0) } as HICON;
        if handle.is_null() {
            handle = unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) }
        }
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: ID as u32,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: SIGNAL,
            hIcon: handle,
            ..Default::default()
        };
        for (slot, ch) in data
            .szTip
            .iter_mut()
            .zip("Sustainer · 開啟工作站設定".encode_utf16())
        {
            *slot = ch
        }
        data
    }
    unsafe extern "system" fn callback(
        hwnd: HWND,
        msg: u32,
        w: WPARAM,
        l: LPARAM,
        _: usize,
        _: usize,
    ) -> LRESULT {
        // SAFETY: Comctl32 invokes this subclass on the owning UI thread.
        // There is one root window and no Rust pointers cross this boundary.
        unsafe {
            if msg == SIGNAL {
                if matches!(
                    l as u32,
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONUP | NIN_SELECT | 1025
                ) {
                    ShowWindow(hwnd, SW_RESTORE);
                    SetForegroundWindow(hwnd);
                }
                return 0;
            }
            if msg == WM_SYSCOMMAND
                && (w & 0xfff0) == SC_MINIMIZE as usize
                && READY.load(Ordering::Acquire)
            {
                ShowWindow(hwnd, SW_HIDE);
                return 0;
            }
            if msg != 0 && msg == CREATED.load(Ordering::Acquire) {
                let ok = Shell_NotifyIconW(NIM_ADD, &icon(hwnd)) != 0;
                READY.store(ok, Ordering::Release);
                if !ok {
                    ShowWindow(hwnd, SW_RESTORE);
                }
            }
            if msg == WM_NCDESTROY {
                remove(hwnd)
            }
            DefSubclassProc(hwnd, msg, w, l)
        }
    }
    fn remove(hwnd: HWND) {
        // SAFETY: the subclass and icon are registered against this HWND and ID.
        unsafe {
            RemoveWindowSubclass(hwnd, Some(callback), ID);
            if READY.swap(false, Ordering::AcqRel) {
                Shell_NotifyIconW(NIM_DELETE, &icon(hwnd));
            }
        }
    }
    pub struct Tray(Option<HWND>);
    impl Tray {
        pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
            let Some(RawWindowHandle::Win32(win)) = cc.window_handle().ok().map(|h| h.as_raw())
            else {
                return Self(None);
            };
            Self::attach(win.hwnd.get() as HWND)
        }
        fn attach(hwnd: HWND) -> Self {
            // SAFETY: eframe provides the root HWND on the window thread.
            unsafe {
                CREATED.store(
                    RegisterWindowMessageW(windows_sys::w!("TaskbarCreated")),
                    Ordering::Release,
                );
                if SetWindowSubclass(hwnd, Some(callback), ID, 0) == 0 {
                    return Self(None);
                }
                if Shell_NotifyIconW(NIM_ADD, &icon(hwnd)) == 0 {
                    RemoveWindowSubclass(hwnd, Some(callback), ID);
                    return Self(None);
                }
            }
            READY.store(true, Ordering::Release);
            Self(Some(hwnd))
        }
        pub fn available(&self) -> bool {
            self.0.is_some() && READY.load(Ordering::Acquire)
        }
        pub fn minimize(&self, ctx: &egui::Context) {
            if let Some(hwnd) = self.0
                && self.available()
            {
                // SAFETY: UI events only call this while the root window exists.
                unsafe {
                    ShowWindow(hwnd, SW_HIDE);
                }
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }
    }
    #[test]
    #[ignore = "requires a disposable desktop with a notification area"]
    fn notification_area_restores_local_window() {
        use std::ptr::null_mut;
        // SAFETY: every message and visibility change targets our own STATIC
        // window. No desktop input or unrelated application is accessed.
        unsafe {
            let hwnd = CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                windows_sys::w!("Sustainer tray test"),
                WS_OVERLAPPEDWINDOW,
                60,
                60,
                290,
                110,
                null_mut(),
                null_mut(),
                null_mut(),
                std::ptr::null(),
            );
            assert!(!hwnd.is_null());
            let tray = Tray::attach(hwnd);
            assert!(tray.available());
            ShowWindow(hwnd, SW_SHOW);
            SendMessageW(hwnd, WM_SYSCOMMAND, SC_MINIMIZE as usize, 0);
            assert_eq!(IsWindowVisible(hwnd), 0);
            SendMessageW(hwnd, SIGNAL, ID, WM_LBUTTONUP as isize);
            assert_ne!(IsWindowVisible(hwnd), 0);
            drop(tray);
            assert!(!READY.load(Ordering::Acquire));
            DestroyWindow(hwnd);
        }
    }
    impl Drop for Tray {
        fn drop(&mut self) {
            if let Some(hwnd) = self.0
                && READY.load(Ordering::Acquire)
            {
                remove(hwnd)
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod native {
    use super::*;
    use ksni::blocking::{Handle, TrayMethods};
    use std::sync::Arc;
    use x11rb::{connection::Connection, protocol::xproto::ConnectionExt};

    struct Item {
        ctx: egui::Context,
        xid: Option<u32>,
        ready: Arc<AtomicBool>,
    }
    impl Item {
        fn show(&self) {
            // An unmapped X11 window may not receive a redraw event until mapped.
            if let Some(window) = self.xid
                && let Ok((conn, _)) = x11rb::connect(None)
            {
                let _ = conn.map_window(window).and_then(|cookie| {
                    let _ = cookie.check();
                    conn.flush()
                });
            }
            self.ctx
                .send_viewport_cmd(egui::ViewportCommand::Visible(true));
            self.ctx
                .send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.ctx.request_repaint();
        }
    }
    impl ksni::Tray for Item {
        fn id(&self) -> String {
            "sustainer-settings".into()
        }
        fn title(&self) -> String {
            "Sustainer · 工作站設定".into()
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            let mut bytes = crate::icon().rgba;
            for p in bytes.as_chunks_mut::<4>().0 {
                p.rotate_right(1)
            }
            vec![ksni::Icon {
                width: 32,
                height: 32,
                data: bytes,
            }]
        }
        fn activate(&mut self, _: i32, _: i32) {
            self.show()
        }
        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            vec![
                ksni::menu::StandardItem {
                    label: "開啟工作站設定".into(),
                    activate: Box::new(|this: &mut Self| this.show()),
                    ..Default::default()
                }
                .into(),
            ]
        }
        fn watcher_offline(&self, _: ksni::OfflineReason) -> bool {
            self.ready.store(false, Ordering::Release);
            self.show();
            true
        }
        fn watcher_online(&self) {
            self.ready.store(true, Ordering::Release)
        }
    }
    pub struct Tray {
        handle: Option<Handle<Item>>,
        ready: Arc<AtomicBool>,
        x11: bool,
    }
    impl Tray {
        pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
            let xid = match cc.window_handle().ok().map(|h| h.as_raw()) {
                Some(RawWindowHandle::Xlib(v)) => Some(v.window as u32),
                Some(RawWindowHandle::Xcb(v)) => Some(v.window.get()),
                _ => None,
            };
            let ready = Arc::new(AtomicBool::new(true));
            let handle = Item {
                ctx: cc.egui_ctx.clone(),
                xid,
                ready: ready.clone(),
            }
            .spawn()
            .ok();
            Self {
                handle,
                ready,
                x11: xid.is_some(),
            }
        }
        pub fn available(&self) -> bool {
            self.ready.load(Ordering::Acquire)
                && self.handle.as_ref().is_some_and(|h| !h.is_closed())
                && self.x11
        }
        pub fn minimize(&self, ctx: &egui::Context) {
            let command = if self.available() {
                egui::ViewportCommand::Visible(false)
            } else {
                egui::ViewportCommand::Minimized(true)
            };
            ctx.send_viewport_cmd(command);
        }
    }
}
