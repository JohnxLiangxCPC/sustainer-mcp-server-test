use crate::{BackendKind, DesktopBackend, PlatformError};

// Linux has no desktop dependencies in Phase 1, even under X11 or Wayland.
pub fn select(_: BackendKind) -> Result<Box<dyn DesktopBackend>, PlatformError> {
    Err(PlatformError::PlatformUnsupported)
}
