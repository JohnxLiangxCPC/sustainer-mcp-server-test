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
    fn capture_screen(&self) -> Result<Screenshot, PlatformError> {
        screen::capture()
    }
}
