use crate::{
    PlatformError::{self, SessionUnavailable},
    Screenshot,
    encode::render,
};
use std::ptr::null_mut;
use windows_sys::Win32::{
    Graphics::Gdi::*,
    System::{RemoteDesktop::*, StationsAndDesktops::*},
    UI::{HiDpi::*, WindowsAndMessaging::*},
};

pub fn interactive() -> bool {
    // SAFETY: WTS supplies the buffer and its byte count. No pointer escapes the probe.
    unsafe {
        let mut buf = null_mut();
        let mut size = 0;
        if WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTSConnectState,
            &mut buf,
            &mut size,
        ) == 0
            || buf.is_null()
        {
            return false;
        }
        let active = size as usize >= size_of::<WTS_CONNECTSTATE_CLASS>()
            && buf.cast::<WTS_CONNECTSTATE_CLASS>().read_unaligned() == WTSActive;
        WTSFreeMemory(buf.cast());
        if !active {
            return false;
        }
        let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desktop.is_null() {
            return false;
        }
        let mut name = [0u16; 64];
        let mut used = 0;
        let read =
            GetUserObjectInformationW(desktop, UOI_NAME, name.as_mut_ptr().cast(), 128, &mut used);
        CloseDesktop(desktop);
        read != 0
            && String::from_utf16_lossy(
                &name[..name.iter().position(|c| *c == 0).unwrap_or(name.len())],
            )
            .eq_ignore_ascii_case("Default")
    }
}

// These resources never leave the blocking thread that acquired them.
struct Frame {
    dpi: DPI_AWARENESS_CONTEXT,
    screen: HDC,
    memory: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
}
impl Drop for Frame {
    fn drop(&mut self) {
        // SAFETY: every non-null field is owned or borrowed by this frame and
        // the original selected object must be restored before deleting the DIB.
        unsafe {
            if !self.previous.is_null() {
                SelectObject(self.memory, self.previous);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.memory.is_null() {
                DeleteDC(self.memory);
            }
            if !self.screen.is_null() {
                ReleaseDC(null_mut(), self.screen);
            }
            if !self.dpi.is_null() {
                SetThreadDpiAwarenessContext(self.dpi);
            }
        }
    }
}

pub fn capture() -> Result<Screenshot, PlatformError> {
    let r = capture_rect(None, Default::default())?;
    Ok(Screenshot {
        png: r.bytes,
        width: r.width,
        height: r.height,
    })
}

fn draw_pointer(dc: HDC, rect: crate::input::Rect) -> bool {
    let mut cursor = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    let mut icon = ICONINFO::default();
    // SAFETY: GetIconInfo gives us two owned bitmaps. The cursor stays shared.
    unsafe {
        if GetCursorInfo(&mut cursor) == 0 {
            return false;
        }
        if cursor.flags & CURSOR_SHOWING == 0 {
            return true;
        }
        if GetIconInfo(cursor.hCursor, &mut icon) == 0 {
            return false;
        }
        let x = cursor
            .ptScreenPos
            .x
            .saturating_sub(rect.x)
            .saturating_sub(icon.xHotspot as i32);
        let y = cursor
            .ptScreenPos
            .y
            .saturating_sub(rect.y)
            .saturating_sub(icon.yHotspot as i32);
        let drawn = DrawIconEx(dc, x, y, cursor.hCursor, 0, 0, 0, null_mut(), DI_NORMAL);
        for bitmap in [icon.hbmMask, icon.hbmColor] {
            if !bitmap.is_null() {
                DeleteObject(bitmap);
            }
        }
        drawn != 0
    }
}
pub fn capture_rect(
    region: Option<crate::input::Rect>,
    options: crate::CaptureOptions,
) -> Result<crate::Rendered, PlatformError> {
    if !interactive() {
        return Err(SessionUnavailable);
    }
    // SAFETY: all GDI operations and cleanup run synchronously on this thread.
    // Size is checked before creating a slice, and GdiFlush completes CPU-visible writes.
    unsafe {
        let mut frame = Frame {
            dpi: SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2),
            screen: null_mut(),
            memory: null_mut(),
            bitmap: null_mut(),
            previous: null_mut(),
        };
        if frame.dpi.is_null() {
            return Err(SessionUnavailable);
        }
        let r = region.unwrap_or(crate::input::Rect {
            x: 0,
            y: 0,
            width: GetSystemMetrics(SM_CXSCREEN),
            height: GetSystemMetrics(SM_CYSCREEN),
        });
        let (w, h) = (r.width, r.height);
        if w <= 0 || h <= 0 || i64::from(w) * i64::from(h) > 32_000_000 {
            return Err(SessionUnavailable);
        }
        let len = (w as usize)
            .checked_mul(h as usize)
            .and_then(|p| p.checked_mul(4))
            .filter(|n| *n <= i32::MAX as usize)
            .ok_or(SessionUnavailable)?;
        frame.screen = GetDC(null_mut());
        if frame.screen.is_null() {
            return Err(SessionUnavailable);
        }
        frame.memory = CreateCompatibleDC(frame.screen);
        if frame.memory.is_null() {
            return Err(SessionUnavailable);
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = null_mut();
        frame.bitmap = CreateDIBSection(
            frame.screen,
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            null_mut(),
            0,
        );
        if frame.bitmap.is_null() || bits.is_null() {
            return Err(SessionUnavailable);
        }
        frame.previous = SelectObject(frame.memory, frame.bitmap);
        if frame.previous.is_null()
            || BitBlt(
                frame.memory,
                0,
                0,
                w,
                h,
                frame.screen,
                r.x,
                r.y,
                SRCCOPY | CAPTUREBLT,
            ) == 0
            || (options.cursor && !draw_pointer(frame.memory, r))
            || GdiFlush() == 0
            || !interactive()
        {
            return Err(SessionUnavailable);
        }
        let pixels = std::slice::from_raw_parts(bits.cast::<u8>(), len);
        render(pixels, w as u32, h as u32, options)
    }
}

#[test]
#[ignore = "requires an unlocked interactive Windows desktop with a test pattern"]
fn interactive_primary_screen_png() {
    let image = capture().unwrap();
    let mut reader = png::Decoder::new(std::io::Cursor::new(image.png))
        .read_info()
        .unwrap();
    let mut decoded = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut decoded).unwrap();
    assert_eq!((frame.width, frame.height), (image.width, image.height));
    assert_eq!(frame.color_type, png::ColorType::Rgb);
    // Sample the center of each quadrant of examples/display-test.html.
    let (w, h) = (frame.width as usize, frame.height as usize);
    for (x, y, expected) in [
        (1, 1, [255, 0, 0]),
        (3, 1, [0, 255, 0]),
        (1, 3, [0, 0, 255]),
        (3, 3, [255, 255, 255]),
    ] {
        let start = ((y * h / 4) * w + x * w / 4) * 3;
        assert!(
            decoded[start..start + 3]
                .iter()
                .zip(expected)
                .all(|(a, b)| a.abs_diff(b) <= 8),
            "unexpected pattern quadrant"
        );
    }
}
