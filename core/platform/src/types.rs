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
}

#[derive(Debug)]
pub struct Screenshot {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformError {
    PlatformUnsupported,
    SessionUnavailable,
}
