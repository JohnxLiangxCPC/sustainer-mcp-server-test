//! A single bounded in-memory upload per task. No externally supplied local paths.
use ToolError::{InvalidArguments, PathDenied, ReadLimitExceeded, UnknownOutcome};
use base64::{Engine, engine::general_purpose::STANDARD};
use mcp_registry::{
    Input, Operation as Op, RegistryError, TaskContext, Tool, ToolError, ToolOutput, ToolRegistry,
    ToolSpec, ValidatedArgs, Workspace,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Seek, SeekFrom, Write},
    sync::Arc,
    time::Duration,
};
use uuid::Uuid;
const CHUNK: usize = 192 * 1024;
struct Transfer(ToolSpec);
pub(super) fn register(r: &mut ToolRegistry) -> Result<(), RegistryError> {
    for &op in Op::ALL.iter().filter(|op| op.transfer()) {
        r.register(Transfer(ToolSpec {
            id: op.id(),
            description: op.description(),
            input: Input::Operation(op),
            read_only: !op.mutates(),
            timeout: Duration::from_secs(120),
            output_schema: json!({"type":"object"}),
        }))?;
    }
    Ok(())
}
struct Upload {
    id: Uuid,
    path: String,
    expected: Option<String>,
    size: usize,
    bytes: Vec<u8>,
}
fn parts(path: &str) -> Result<Vec<&str>, ToolError> {
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() > 32
        || parts
            .iter()
            .any(|s| s.is_empty() || s.starts_with('.') || s.contains(['\\', ':']) || s.len() > 255)
    {
        return Err(PathDenied);
    }
    Ok(parts)
}
fn parent(
    mut root: Arc<dyn Workspace>,
    path: &str,
    create: bool,
) -> Result<(Arc<dyn Workspace>, &str), ToolError> {
    let mut components = parts(path)?;
    let name = components.pop().ok_or(PathDenied)?;
    for part in components {
        root = root.child(part, create)?;
    }
    Ok((root, name))
}
fn upload(
    slot: &mut Option<Upload>,
    op: Op,
    args: &Value,
    root: Arc<dyn Workspace>,
    ctx: &TaskContext,
) -> Result<Value, ToolError> {
    if op == Op::UploadBegin {
        if slot.is_some() {
            return Err(ToolError::ResourceBusy);
        }
        let path = args["path"].as_str().ok_or(InvalidArguments)?;
        parts(path)?;
        let expected = args["sha256"].as_str().map(str::to_ascii_lowercase);
        if expected
            .as_ref()
            .is_some_and(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(InvalidArguments);
        }
        let id = Uuid::new_v4();
        *slot = Some(Upload {
            id,
            path: path.into(),
            expected,
            size: args["size"].as_u64().ok_or(InvalidArguments)? as usize,
            bytes: vec![],
        });
        return Ok(json!({"upload_id":id,"max_chunk_bytes":CHUNK,"next_offset":0}));
    }
    let id = Uuid::parse_str(args["upload_id"].as_str().ok_or(InvalidArguments)?)
        .map_err(|_| InvalidArguments)?;
    let u = slot.as_mut().filter(|u| u.id == id).ok_or(PathDenied)?;
    match op {
        Op::UploadAbort => {
            *slot = None;
            Ok(json!({"aborted":true}))
        }
        Op::UploadChunk => {
            let data = STANDARD
                .decode(args["data"].as_str().ok_or(InvalidArguments)?)
                .map_err(|_| InvalidArguments)?;
            if args["offset"].as_u64() != Some(u.bytes.len() as u64)
                || data.is_empty()
                || data.len() > CHUNK
                || u.bytes.len() + data.len() > u.size
            {
                return Err(InvalidArguments);
            }
            u.bytes.extend(data);
            Ok(json!({"next_offset":u.bytes.len()}))
        }
        Op::UploadFinish => {
            if u.size != u.bytes.len() {
                return Err(InvalidArguments);
            }
            let hash = format!("{:x}", Sha256::digest(&u.bytes));
            if u.expected.as_ref().is_some_and(|s| s != &hash) {
                return Err(InvalidArguments);
            }
            if ctx.cancelled() {
                return Err(ToolError::Cancelled);
            }
            let (dir, name) = parent(root, &u.path, true)?;
            let mut file = dir.create(name)?;
            file.write_all(&u.bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| UnknownOutcome)?;
            let size = u.size;
            *slot = None;
            Ok(json!({"bytes":size,"sha256":hash}))
        }
        _ => Err(InvalidArguments),
    }
}
impl Tool for Transfer {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }
    fn execute(&self, ctx: &TaskContext, v: ValidatedArgs) -> Result<ToolOutput, ToolError> {
        let ValidatedArgs::Workspace { op, args, root } = v else {
            return Err(InvalidArguments);
        };
        if self.0.input != Input::Operation(op) {
            return Err(InvalidArguments);
        }
        if op.mutates() {
            return ctx
                .with_state(|s| upload(s, op, &args, root, ctx))
                .map(ToolOutput::Data);
        }
        let (dir, name) = parent(root, args["path"].as_str().ok_or(InvalidArguments)?, false)?;
        let mut f = dir.open(name)?;
        let size = f.metadata().map_err(|_| PathDenied)?.len();
        if size > 1 << 30 {
            return Err(ReadLimitExceeded);
        }
        let mut buf = vec![0; CHUNK];
        let data = if op == Op::Digest {
            let mut hash = Sha256::new();
            let mut left = size;
            while left > 0 {
                if ctx.cancelled() {
                    return Err(ToolError::Cancelled);
                }
                let n = CHUNK.min(left as usize);
                f.read_exact(&mut buf[..n]).map_err(|_| PathDenied)?;
                hash.update(&buf[..n]);
                left -= n as u64;
            }
            json!({"size":size,"sha256":format!("{:x}",hash.finalize())})
        } else {
            let at = args["offset"]
                .as_u64()
                .filter(|i| *i <= size)
                .ok_or(InvalidArguments)?;
            let len = args["length"]
                .as_u64()
                .unwrap_or(CHUNK as u64)
                .min(size - at);
            f.seek(SeekFrom::Start(at))
                .and_then(|_| f.read_exact(&mut buf[..len as usize]))
                .map_err(|_| PathDenied)?;
            json!({"data":STANDARD.encode(&buf[..len as usize]),"size":size,"next_offset":at+len,"eof":at+len==size})
        };
        Ok(ToolOutput::Data(data))
    }
}
