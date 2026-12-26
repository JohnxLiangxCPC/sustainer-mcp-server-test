//! Resolve portable project paths by walking pinned handles only.
use mcp_registry::{ToolError, ToolError::PathDenied, Workspace};
use std::sync::Arc;
pub(crate) fn parts(path: &str) -> Result<Vec<&str>, ToolError> {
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
pub(crate) fn parent(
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
