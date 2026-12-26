mod input;
mod screen;
use crate::{BackendKind, DesktopBackend, DesktopCapability, PlatformError, Screenshot};

pub fn select(kind: BackendKind) -> Result<Box<dyn DesktopBackend>, PlatformError> {
    match kind {
        BackendKind::Windows | BackendKind::Auto => Ok(Box::new(Windows)),
        _ => Err(PlatformError::PlatformUnsupported),
    }
}
struct Windows;
impl DesktopBackend for Windows {
    fn supports(&self, _: DesktopCapability) -> bool {
        screen::interactive()
    }
    fn scene(&self) -> Result<crate::Scene, PlatformError> {
        visual::scene()
    }
    fn capture_rect(&self, rect: crate::input::Rect) -> Result<Screenshot, PlatformError> {
        visual::capture(rect)
    }
    fn focus(&self, w: &crate::Window) -> Result<(), PlatformError> {
        visual::focus(w)
    }
    fn act(
        &self,
        w: &crate::Window,
        a: &crate::input::Action,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<usize, PlatformError> {
        input::act(w, a, cancelled)
    }
    fn capture_screen(&self) -> Result<Screenshot, PlatformError> {
        screen::capture()
    }
}
mod visual;
