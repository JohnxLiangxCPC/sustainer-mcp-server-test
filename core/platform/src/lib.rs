//! Target selection is independent of permission and never opens a display on construction.
pub mod input;
#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod native;
#[cfg(windows)]
#[path = "windows/mod.rs"]
mod native;
mod traits;
mod types;
pub mod ui;
use std::sync::{Arc, OnceLock};
pub use traits::*;
pub use types::*;

type Backend = Box<dyn DesktopBackend>;
type Factory = dyn Fn() -> Result<Backend, PlatformError> + Send + Sync;
struct Inner {
    factory: Box<Factory>,
    backend: OnceLock<Result<Backend, PlatformError>>,
}
#[derive(Clone)]
pub struct PlatformHandle(Arc<Inner>);

impl PlatformHandle {
    pub fn new(kind: BackendKind) -> Self {
        Self::with_factory(move || native::select(kind))
    }
    pub fn with_factory(
        factory: impl Fn() -> Result<Backend, PlatformError> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(Inner {
            factory: Box::new(factory),
            backend: OnceLock::new(),
        }))
    }
    fn backend(&self) -> Result<&dyn DesktopBackend, PlatformError> {
        self.0
            .backend
            .get_or_init(|| (self.0.factory)())
            .as_deref()
            .map_err(|e| *e)
    }
    pub fn require(&self, cap: DesktopCapability) -> Result<(), PlatformError> {
        if self.backend()?.supports(cap) {
            Ok(())
        } else {
            Err(PlatformError::SessionUnavailable)
        }
    }
    pub fn capture_screen(&self) -> Result<Screenshot, PlatformError> {
        self.require(DesktopCapability::ScreenCapture)?;
        self.backend()?.capture_screen()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Mock;
    impl DesktopBackend for Mock {
        fn supports(&self, _: DesktopCapability) -> bool {
            true
        }
        fn capture_screen(&self) -> Result<Screenshot, PlatformError> {
            Err(PlatformError::SessionUnavailable)
        }
    }

    #[test]
    fn clones_share_a_lazy_backend() {
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let handle = PlatformHandle::with_factory(move || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(Mock))
        });
        let other = handle.clone();
        assert_eq!(count.load(Ordering::SeqCst), 0);
        handle.require(DesktopCapability::ScreenCapture).unwrap();
        assert_eq!(
            other.capture_screen().unwrap_err(),
            PlatformError::SessionUnavailable
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
    #[test]
    fn reserved_and_disabled_backends_never_fall_back() {
        for kind in [BackendKind::None, BackendKind::X11, BackendKind::Wayland] {
            assert_eq!(
                PlatformHandle::new(kind).require(DesktopCapability::ScreenCapture),
                Err(PlatformError::PlatformUnsupported)
            );
        }
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_is_headless() {
        for kind in [BackendKind::Auto, BackendKind::Windows] {
            assert_eq!(
                PlatformHandle::new(kind).capture_screen().unwrap_err(),
                PlatformError::PlatformUnsupported
            );
        }
    }
}

#[cfg(any(windows, test))]
mod encode;

impl PlatformHandle {
    pub fn scene(&self) -> Result<Scene, PlatformError> {
        self.require(DesktopCapability::Visual)?;
        self.backend()?.scene()
    }
    pub fn capture_rect(&self, rect: input::Rect) -> Result<Screenshot, PlatformError> {
        self.require(DesktopCapability::Visual)?;
        self.backend()?.capture_rect(rect)
    }
    pub fn render_rect(
        &self,
        rect: input::Rect,
        options: CaptureOptions,
    ) -> Result<Rendered, PlatformError> {
        self.require(DesktopCapability::Visual)?;
        self.backend()?.render_rect(rect, options)
    }
    pub fn focus(&self, window: &Window) -> Result<(), PlatformError> {
        self.require(DesktopCapability::PhysicalInput)?;
        self.backend()?.focus(window)
    }
    pub fn act(
        &self,
        window: &Window,
        action: &input::Action,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<usize, PlatformError> {
        self.require(DesktopCapability::PhysicalInput)?;
        self.backend()?.act(window, action, cancelled)
    }
}
