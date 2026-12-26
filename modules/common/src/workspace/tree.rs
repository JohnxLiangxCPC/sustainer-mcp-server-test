use super::paths;
use mcp_registry::{TaskContext, ToolError, Workspace, WorkspaceEntry};
use serde_json::{Value, json};
use std::sync::Arc;

struct Tree<'a> {
    ctx: &'a TaskContext,
    remaining: usize,
    limit: usize,
    truncated: bool,
    entries: Vec<Value>,
}

impl Tree<'_> {
    fn visit(&mut self, dir: &dyn Workspace, prefix: &str, depth: u64) -> Result<(), ToolError> {
        let (entries, capped) = dir.entries(self.ctx, &mut self.remaining)?;
        self.truncated |= capped;
        for (name, kind) in entries {
            if self.ctx.cancelled() {
                return Err(ToolError::Cancelled);
            }
            if self.entries.len() == self.limit {
                self.truncated = true;
                break;
            }
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if path.encode_utf16().count() > 1024 || path.split('/').count() > 32 {
                self.truncated = true;
                continue;
            }
            match kind {
                WorkspaceEntry::File(bytes) => self
                    .entries
                    .push(json!({"path":path,"type":"file","bytes":bytes})),
                WorkspaceEntry::Directory => {
                    self.entries.push(json!({"path":path,"type":"directory"}));
                    if depth > 1 {
                        let sub = dir.child(&name, false)?;
                        self.visit(sub.as_ref(), &path, depth - 1)?;
                    }
                }
            }
        }
        Ok(())
    }
}
pub(super) fn inspect(
    mut root: Arc<dyn Workspace>,
    args: &Value,
    ctx: &TaskContext,
) -> Result<Value, ToolError> {
    let prefix = args["path"].as_str().unwrap_or(".");
    let prefix = if prefix == "." {
        ""
    } else {
        for name in paths::parts(prefix)? {
            root = root.child(name, false)?;
        }
        prefix
    };
    let mut tree = Tree {
        ctx,
        remaining: 4096,
        limit: args["limit"].as_u64().unwrap_or(128) as usize,
        truncated: false,
        entries: vec![],
    };
    tree.visit(root.as_ref(), prefix, args["depth"].as_u64().unwrap_or(3))?;
    Ok(json!({"entries":tree.entries,"truncated":tree.truncated}))
}
