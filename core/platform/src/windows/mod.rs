mod input;
mod screen;
mod uia;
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
        let r = visual::capture(rect, Default::default())?;
        Ok(Screenshot {
            png: r.bytes,
            width: r.width,
            height: r.height,
        })
    }
    fn render_rect(
        &self,
        rect: crate::input::Rect,
        options: crate::CaptureOptions,
    ) -> Result<crate::Rendered, PlatformError> {
        visual::capture(rect, options)
    }
    fn focus(&self, w: &crate::Window) -> Result<(), PlatformError> {
        visual::focus(w)
    }
    fn ui_tree(
        &self,
        w: &crate::Window,
        limit: usize,
        depth: usize,
        stop: &dyn Fn() -> bool,
    ) -> Result<crate::ui::Tree, PlatformError> {
        uia::tree(w, limit, depth, stop)
    }
    fn ui_call(
        &self,
        w: &crate::Window,
        e: &crate::ui::Element,
        req: crate::ui::Request<'_>,
        stop: &dyn Fn() -> bool,
    ) -> Result<String, PlatformError> {
        uia::call(w, e, req, stop)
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
