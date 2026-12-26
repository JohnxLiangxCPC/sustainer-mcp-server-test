//! Native positive test. Operates only on its own disposable EDIT control.
#![cfg(windows)]
use mcp_platform::{
    BackendKind, PlatformError, PlatformHandle,
    input::{Action, Button, Point},
};
use std::{
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::{Input::KeyboardAndMouse::SetFocus, WindowsAndMessaging::*};

fn pump() {
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(240) {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "requires a disposable interactive Windows VM"]
fn native_input_into_own_edit_control() {
    assert_eq!(
        std::env::var("SUSTAINER_DISPOSABLE_DESKTOP").as_deref(),
        Ok("1")
    );
    let handle = PlatformHandle::new(BackendKind::Windows);
    let class: Vec<_> = "EDIT\0".encode_utf16().collect();
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            class.as_ptr(),
            null(),
            WS_POPUP | WS_VISIBLE | WS_BORDER,
            50,
            50,
            460,
            200,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        )
    };
    assert!(!hwnd.is_null());
    unsafe {
        SetForegroundWindow(hwnd);
        SetFocus(hwnd);
    }
    pump();
    let scene = handle.scene().unwrap();
    assert!(!scene.displays.is_empty());
    let w = scene
        .windows
        .iter()
        .find(|w| w.native == hwnd as usize)
        .unwrap();
    assert!(w.focused);
    let shot = handle.capture_rect(w.bounds).unwrap();
    assert_eq!(shot.width, w.bounds.width as u32);
    let p = Point {
        x: w.bounds.x + 60,
        y: w.bounds.y + 30,
    };
    let mut stale = w.clone();
    stale.created += 1;
    assert_eq!(
        handle.act(&stale, &Action::Move(p), &|| false),
        Err(PlatformError::TargetChanged)
    );
    assert_eq!(
        handle.act(w, &Action::Click(p, Button::Left, 1), &|| false),
        Ok(3)
    );
    pump();
    assert_eq!(handle.scene().unwrap().cursor, p);
    handle.focus(w).unwrap();
    let outside = Point {
        x: w.bounds.x - 1,
        y: p.y,
    };
    assert_eq!(
        handle.act(w, &Action::Move(outside), &|| false),
        Err(PlatformError::TargetChanged)
    );
    let end = Point {
        x: p.x + 40,
        y: p.y,
    };
    let drag = Action::Drag {
        start: p,
        end,
        button: Button::Left,
        steps: 5,
        duration_ms: 80,
    };
    assert_eq!(handle.act(w, &drag, &|| false), Ok(8));
    pump();
    assert_eq!(handle.scene().unwrap().cursor, end);
    for horizontal in [false, true] {
        assert_eq!(
            handle.act(w, &Action::Scroll(p, horizontal, 1), &|| false),
            Ok(2)
        );
        pump();
    }
    assert_eq!(handle.act(w, &Action::Text("A字".into()), &|| false), Ok(4));
    pump();
    let read = || {
        let mut buf = [0u16; 64];
        let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), 64) };
        String::from_utf16_lossy(&buf[..len as usize])
    };
    assert_eq!(read(), "A字");
    let fresh = handle
        .scene()
        .unwrap()
        .windows
        .into_iter()
        .find(|w| w.native == hwnd as usize)
        .unwrap();
    assert_eq!(
        handle.act(
            &fresh,
            &Action::Keys(vec!["shift".into(), "home".into()], 0),
            &|| false
        ),
        Ok(4)
    );
    pump();
    // EM_GETSEL returns packed start/end for this short test string.
    assert_eq!(unsafe { SendMessageW(hwnd, 0x00b0, 0, 0) }, 2 << 16);
    handle
        .act(&fresh, &Action::Keys(vec!["backspace".into()], 0), &|| {
            false
        })
        .unwrap();
    pump();
    assert_eq!(read(), "");
    unsafe {
        DestroyWindow(hwnd);
    }
}
