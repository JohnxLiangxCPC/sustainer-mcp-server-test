use crate::{DesktopCapability, PlatformError, Screenshot};

pub trait DesktopBackend: Send + Sync {
    fn supports(&self, capability: DesktopCapability) -> bool;
    fn capture_screen(&self) -> Result<Screenshot, PlatformError>;
    fn scene(&self) -> Result<crate::Scene, PlatformError> {
        Err(PlatformError::PlatformUnsupported)
    }
    fn capture_rect(&self, _rect: crate::input::Rect) -> Result<Screenshot, PlatformError> {
        Err(PlatformError::PlatformUnsupported)
    }
    fn focus(&self, _window: &crate::Window) -> Result<(), PlatformError> {
        Err(PlatformError::PlatformUnsupported)
    }
    fn ui_tree(
        &self,
        _: &crate::Window,
        _: usize,
        _: usize,
        _: &dyn Fn() -> bool,
    ) -> Result<crate::ui::Tree, PlatformError> {
        Err(PlatformError::PlatformUnsupported)
    }
    fn ui_call(
        &self,
        _: &crate::Window,
        _: &crate::ui::Element,
        _: crate::ui::Request<'_>,
        _: &dyn Fn() -> bool,
    ) -> Result<String, PlatformError> {
        Err(PlatformError::PlatformUnsupported)
    }
    fn act(
        &self,
        _window: &crate::Window,
        _action: &crate::input::Action,
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<usize, PlatformError> {
        Err(PlatformError::PlatformUnsupported)
    }
}
