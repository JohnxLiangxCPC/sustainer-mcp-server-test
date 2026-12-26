//! Rust adaptation of NVIDIA NOCA WindowsSendInputExecutor and visual preflight.
//! Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
//! Apache-2.0, see third_party/noca. Uses the local task lease for cancellation.
use super::{screen, visual};
use crate::{
    PlatformError::{self, InvalidInput, TargetChanged},
    Window,
    input::*,
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

fn record(event: &Event, desktop: Rect) -> Result<INPUT, PlatformError> {
    use Event::*;
    let mut mouse = MOUSEINPUT::default();
    match *event {
        Move(p) => {
            (mouse.dx, mouse.dy) = desktop.absolute(p)?;
            mouse.dwFlags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
        }
        Wheel {
            detents,
            horizontal,
        } => {
            mouse.mouseData = detents.checked_mul(120).ok_or(InvalidInput)? as u32;
            mouse.dwFlags = if horizontal {
                MOUSEEVENTF_HWHEEL
            } else {
                MOUSEEVENTF_WHEEL
            };
        }
        Down(Control::Button(b)) | Up(Control::Button(b)) => {
            mouse.dwFlags = match (b, matches!(event, Up(_))) {
                (Button::Left, false) => MOUSEEVENTF_LEFTDOWN,
                (Button::Left, true) => MOUSEEVENTF_LEFTUP,
                (Button::Right, false) => MOUSEEVENTF_RIGHTDOWN,
                (Button::Right, true) => MOUSEEVENTF_RIGHTUP,
                (Button::Middle, false) => MOUSEEVENTF_MIDDLEDOWN,
                (Button::Middle, true) => MOUSEEVENTF_MIDDLEUP,
            };
        }
        Down(c) | Up(c) => {
            let (scan, mut flags) = match c {
                Control::Key(v) => {
                    let code = unsafe { MapVirtualKeyW(v.into(), MAPVK_VK_TO_VSC) } as u16;
                    if code == 0 {
                        return Err(InvalidInput);
                    }
                    (
                        code,
                        KEYEVENTF_SCANCODE
                            | if matches!(v, 33..=40 | 45 | 46) {
                                KEYEVENTF_EXTENDEDKEY
                            } else {
                                0
                            },
                    )
                }
                Control::Unicode(unit) => (unit, KEYEVENTF_UNICODE),
                Control::Button(_) => return Err(InvalidInput),
            };
            if matches!(event, Up(_)) {
                flags |= KEYEVENTF_KEYUP
            }
            let ki = KEYBDINPUT {
                wScan: scan,
                dwFlags: flags,
                ..Default::default()
            };
            return Ok(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki },
            });
        }
    }
    Ok(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: mouse },
    })
}

fn preflight(w: &Window, desktop: Rect, batch: &[Event]) -> Result<(), PlatformError> {
    let hwnd = w.native as HWND;
    if !w.focused
        || !screen::interactive()
        || visual::bounds()? != desktop
        || visual::snapshot(hwnd).as_ref() != Some(w)
    {
        return Err(TargetChanged);
    }
    // SAFETY: only compare OS handles with the freshly resolved generation.
    unsafe {
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(0, &mut gui) == 0
            || gui.hwndActive != hwnd
            || (!gui.hwndCapture.is_null() && GetAncestor(gui.hwndCapture, GA_ROOT) != hwnd)
        {
            return Err(TargetChanged);
        }
        for e in batch {
            if let Event::Move(p) = e {
                let point = POINT { x: p.x, y: p.y };
                if !w.bounds.contains(*p)
                    || !desktop.contains(*p)
                    || GetAncestor(WindowFromPoint(point), GA_ROOT) != hwnd
                {
                    return Err(TargetChanged);
                }
            }
            if matches!(e, Event::Down(Control::Key(_) | Control::Unicode(_)))
                && GetAncestor(gui.hwndFocus, GA_ROOT) != hwnd
            {
                return Err(TargetChanged);
            }
        }
    }
    Ok(())
}
pub(super) fn act(
    w: &Window,
    a: &Action,
    cancelled: &dyn Fn() -> bool,
) -> Result<usize, PlatformError> {
    let _dpi = visual::Dpi::enter()?;
    let desktop = visual::bounds()?;
    // Do not release a button or modifier held by the local operator.
    for key in [
        VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN,
    ] {
        if unsafe { GetAsyncKeyState(i32::from(key)) } < 0 {
            return Err(TargetChanged);
        }
    }
    dispatch(
        a,
        cancelled,
        |batch| preflight(w, desktop, batch),
        |batch| {
            let events = batch
                .iter()
                .map(|e| record(e, desktop))
                .collect::<Result<Vec<_>, _>>()?;
            // SAFETY: all records are initialized and the OS copies the bounded array.
            Ok(unsafe {
                SendInput(
                    events.len() as u32,
                    events.as_ptr(),
                    size_of::<INPUT>() as i32,
                )
            } as usize)
        },
    )
}
