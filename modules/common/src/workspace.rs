pub(crate) mod paths;
mod text;
mod tree;
use mcp_registry::{
    Input, Operation as Op, RegistryError, TaskContext, Tool, ToolError, ToolOutput, ToolRegistry,
    ToolSpec, ValidatedArgs,
};
use serde_json::json;
use std::{
    fs::File,
    io::{Read, Seek, Write},
    time::Duration,
};
const MAX_BYTES: u64 = 1_048_576;
fn read_bounded(file: &mut File) -> Result<Vec<u8>, ToolError> {
    let mut data = vec![];
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|_| ToolError::PathDenied)?;
    if data.len() as u64 > MAX_BYTES {
        return Err(ToolError::ReadLimitExceeded);
    }
    Ok(data)
}
fn write(mut file: File, data: &[u8]) -> Result<ToolOutput, ToolError> {
    write_checked(&mut file, data)?;
    Ok(ToolOutput::Data(json!({"bytes":data.len()})))
}
fn write_checked(file: &mut File, data: &[u8]) -> Result<(), ToolError> {
    // The verified handle is never reopened by name. Report an uncertain
    // outcome on any failure after the first write instead of replaying it.
    file.write_all(data)
        .and_then(|_| file.set_len(data.len() as u64))
        .and_then(|_| file.sync_all())
        .map_err(|_| ToolError::UnknownOutcome)
}

struct Files(ToolSpec);
pub fn register(registry: &mut ToolRegistry) -> Result<(), RegistryError> {
    for &op in Op::ALL
        .iter()
        .filter(|op| op.workspace() && !op.transfer() && !op.terminal())
    {
        let spec = ToolSpec {
            id: op.id(),
            description: op.description(),
            input: Input::Operation(op),
            read_only: !op.mutates(),
            timeout: Duration::from_secs(30),
            output_schema: json!({"type":"object"}),
        };
        registry.register(Files(spec))?;
    }
    Ok(())
}
impl Tool for Files {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }
    fn execute(&self, ctx: &TaskContext, v: ValidatedArgs) -> Result<ToolOutput, ToolError> {
        let ValidatedArgs::Workspace { op, args, root } = v else {
            return Err(ToolError::InvalidArguments);
        };
        if self.0.input != Input::Operation(op) {
            return Err(ToolError::InvalidArguments);
        }
        if ctx.cancelled() {
            return Err(ToolError::Cancelled);
        }
        let name = args["name"].as_str().unwrap_or_default();
        let data = match op {
            Op::ProjectCreate => {
                let path = args["path"].as_str().ok_or(ToolError::InvalidArguments)?;
                let text = args["text"].as_str().ok_or(ToolError::InvalidArguments)?;
                let parents = args["create_parents"].as_bool().unwrap_or(false);
                let (dir, name) = paths::parent(root, path, parents)?;
                if ctx.cancelled() {
                    return Err(ToolError::Cancelled);
                }
                write(dir.create(name)?, text.as_bytes())?;
                json!({"bytes":text.len(),"sha256":text::digest(text)})
            }
            Op::Create | Op::Edit => {
                let text = args["text"].as_str().ok_or(ToolError::InvalidArguments)?;
                let file = if op == Op::Create {
                    root.create(name)?
                } else {
                    let mut f = root.edit(name)?;
                    let current = read_bounded(&mut f)?;
                    std::str::from_utf8(&current).map_err(|_| ToolError::InvalidUtf8)?;
                    f.rewind().map_err(|_| ToolError::PathDenied)?;
                    if ctx.cancelled() {
                        return Err(ToolError::Cancelled);
                    }
                    f
                };
                return write(file, text.as_bytes());
            }
            Op::Copy | Op::Rename => {
                let dest = args["destination"]
                    .as_str()
                    .ok_or(ToolError::InvalidArguments)?;
                if op == Op::Copy {
                    let data = read_bounded(&mut root.open(name)?)?;
                    if ctx.cancelled() {
                        return Err(ToolError::Cancelled);
                    }
                    return write(root.create(dest)?, &data);
                }
                root.move_file(name, dest)?;
                json!({"moved":true})
            }
            Op::ReadLines => text::read_lines(root, &args)?,
            Op::TextSearch => text::search(root, &args, ctx)?,
            Op::Replace | Op::ApplyChanges => text::replace(root, &args, ctx)?,
            Op::Tree => tree::inspect(root, &args, ctx)?,
            Op::Info => {
                let m = root
                    .open(name)?
                    .metadata()
                    .map_err(|_| ToolError::PathDenied)?;
                json!({"name":name,"bytes":m.len()})
            }
            Op::List | Op::Search => {
                let (entries, truncated) =
                    root.list(args["query"].as_str().unwrap_or_default(), ctx)?;
                let files = entries
                    .iter()
                    .map(|(name, size)| json!({"name":name,"bytes":size}))
                    .collect::<Vec<_>>();
                json!({"files":files,"truncated":truncated})
            }
            _ => return Err(ToolError::InvalidArguments),
        };
        Ok(ToolOutput::Data(data))
    }
}
