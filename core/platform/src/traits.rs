use crate::{DesktopCapability, PlatformError, Screenshot};

pub trait DesktopBackend: Send + Sync {
    fn supports(&self, capability: DesktopCapability) -> bool;
    fn capture_screen(&self) -> Result<Screenshot, PlatformError>;
}
