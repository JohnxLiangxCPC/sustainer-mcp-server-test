pub(super) mod visual;
use mcp_platform::{DesktopCapability, PlatformError, PlatformHandle};
use mcp_registry::{Input, TaskContext, Tool, ToolError, ToolOutput, ToolSpec, ValidatedArgs};
use serde_json::json;
use std::time::Duration;

pub struct Capture {
    platform: PlatformHandle,
    spec: ToolSpec,
}

fn error(e: PlatformError) -> ToolError {
    match e {
        PlatformError::InvalidInput => ToolError::InvalidArguments,
        PlatformError::Cancelled => ToolError::Cancelled,
        PlatformError::UnknownOutcome => ToolError::UnknownOutcome,
        PlatformError::TargetChanged => ToolError::TargetChanged,
        PlatformError::SessionUnavailable => ToolError::SessionUnavailable,
        PlatformError::PlatformUnsupported => ToolError::PlatformUnsupported,
    }
}

impl Capture {
    pub fn new(platform: PlatformHandle) -> Self {
        Self {
            platform,
            spec: ToolSpec {
                id: "common.desktop.screen.capture",
                description: "Capture the primary interactive display as a PNG.",
                input: Input::Screen,
                read_only: true,
                timeout: Duration::from_secs(30),
                output_schema: json!({"type":"object","properties":{
                "width":{"type":"integer","minimum":1},"height":{"type":"integer","minimum":1}
            },"required":["width","height"],"additionalProperties":false}),
            },
        }
    }
}
impl Tool for Capture {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    fn available(&self) -> Result<(), ToolError> {
        self.platform
            .require(DesktopCapability::ScreenCapture)
            .map_err(error)
    }
    fn execute(&self, ctx: &TaskContext, args: ValidatedArgs) -> Result<ToolOutput, ToolError> {
        if !matches!(args, ValidatedArgs::Screen) {
            return Err(ToolError::InvalidArguments);
        }
        if ctx.cancelled() {
            return Err(ToolError::Cancelled);
        }
        let screen = self.platform.capture_screen().map_err(error)?;
        Ok(ToolOutput::Image {
            png: screen.png,
            width: screen.width,
            height: screen.height,
        })
    }
}
