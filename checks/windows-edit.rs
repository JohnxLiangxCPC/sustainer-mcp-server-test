//! A disposable, single-purpose input target. Only reads its own window.
#![windows_subsystem = "windows"]
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
type Handle = *mut c_void;
#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: Handle,
        menu: Handle,
        instance: Handle,
        param: *const c_void,
    ) -> Handle;
    fn SetForegroundWindow(w: Handle) -> i32;
    fn SetFocus(w: Handle) -> Handle;
    fn PeekMessageW(msg: *mut c_void, w: Handle, a: u32, b: u32, mode: u32) -> i32;
    fn TranslateMessage(msg: *const c_void) -> i32;
    fn DispatchMessageW(msg: *const c_void) -> isize;
    fn GetWindowTextW(w: Handle, text: *mut u16, size: i32) -> i32;
    fn DestroyWindow(w: Handle) -> i32;
}
fn main() -> std::process::ExitCode {
    let class: Vec<_> = "EDIT\0".encode_utf16().collect();
    // SAFETY: only our own window receives messages. The aligned message
    // storage exceeds the size of a Win64 MSG, and the text buffer is bounded.
    unsafe {
        let w = CreateWindowExW(
            8,
            class.as_ptr(),
            null(),
            0x90800000,
            60,
            60,
            460,
            200,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        if w.is_null() {
            return 2.into();
        }
        SetForegroundWindow(w);
        SetFocus(w);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(12) {
            let mut msg = [0u64; 16];
            let ptr = msg.as_mut_ptr().cast();
            while PeekMessageW(ptr, null_mut(), 0, 0, 1) > 0 {
                TranslateMessage(ptr);
                DispatchMessageW(ptr);
            }
            let mut text = [0u16; 64];
            let n = GetWindowTextW(w, text.as_mut_ptr(), 64);
            if n > 0 && String::from_utf16_lossy(&text[..n as usize]) == "synthetic-marker" {
                DestroyWindow(w);
                return 0.into();
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        DestroyWindow(w);
    }
    3.into()
}
