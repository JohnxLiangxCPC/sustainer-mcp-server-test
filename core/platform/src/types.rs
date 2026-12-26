#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackendKind {
    #[default]
    Auto,
    Windows,
    X11,
    Wayland,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopCapability {
    ScreenCapture,
    Visual,
    Semantic,
    PhysicalInput,
}

#[derive(Debug)]
pub struct Screenshot {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformError {
    InvalidInput,
    Cancelled,
    UnknownOutcome,
    TargetChanged,
    PlatformUnsupported,
    SessionUnavailable,
}

use crate::input::{Point, Rect};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Display {
    pub bounds: Rect,
    pub primary: bool,
    pub dpi: u32,
}
/// Internal identity. The MCP boundary exposes only a task-local reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub native: usize,
    pub pid: u32,
    pub created: u64,
    pub executable: String,
    pub bounds: Rect,
    pub title: String,
    pub focused: bool,
    pub dpi: u32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scene {
    pub desktop: Rect,
    pub cursor: Point,
    pub displays: Vec<Display>,
    pub windows: Vec<Window>,
}
