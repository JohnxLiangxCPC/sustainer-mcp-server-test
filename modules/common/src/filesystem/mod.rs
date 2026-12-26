use mcp_registry::{Input, TaskContext, Tool, ToolError, ToolOutput, ToolSpec, ValidatedArgs};
use serde_json::json;
use std::{io::Read, time::Duration};

pub struct ReadFile(ToolSpec);
impl ReadFile {
    pub fn new() -> Self {
        Self(ToolSpec {
            id: "common.filesystem.file.read",
            description: "Read UTF-8 text by relative path. Supply zero-based root_index when several roots are configured.",
            input: Input::File,
            read_only: true,
            timeout: Duration::from_secs(30),
            output_schema: json!({"type":"object","properties":{
                "text":{"type":"string"},"bytes":{"type":"integer","minimum":0}
            },"required":["text","bytes"],"additionalProperties":false}),
        })
    }
}

impl Tool for ReadFile {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }
    fn execute(&self, ctx: &TaskContext, args: ValidatedArgs) -> Result<ToolOutput, ToolError> {
        let ValidatedArgs::File {
            mut file, limit, ..
        } = args
        else {
            return Err(ToolError::InvalidArguments);
        };
        let mut contents = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        // Read at most one byte beyond the cap to detect growth after authorization.
        loop {
            if ctx.cancelled() {
                return Err(ToolError::Cancelled);
            }
            let remaining = limit - contents.len();
            let size = buf.len().min(remaining.saturating_add(1));
            let n = file
                .read(&mut buf[..size])
                .map_err(|_| ToolError::PathDenied)?;
            if n > remaining {
                return Err(ToolError::ReadLimitExceeded);
            }
            if n == 0 {
                break;
            }
            contents
                .try_reserve(n)
                .map_err(|_| ToolError::ReadLimitExceeded)?;
            contents.extend_from_slice(&buf[..n]);
        }
        String::from_utf8(contents)
            .map(ToolOutput::Text)
            .map_err(|_| ToolError::InvalidUtf8)
    }
}
