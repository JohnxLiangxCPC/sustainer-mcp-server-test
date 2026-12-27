//! Work on one bounded UTF-8 snapshot, preserving original line endings.
use super::{paths::parent, read_bounded};
use mcp_registry::{ToolError, Workspace};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Seek, sync::Arc};

const PAGE_BYTES: usize = 64 * 1024;

fn read_text(file: &mut File) -> Result<String, ToolError> {
    let bytes = read_bounded(file)?;
    if bytes.contains(&0) {
        return Err(ToolError::InvalidUtf8);
    }
    String::from_utf8(bytes).map_err(|_| ToolError::InvalidUtf8)
}

pub(super) fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn revision(text: &str, args: &Value) -> Result<String, ToolError> {
    let sha = digest(text);
    if args["expected_sha256"]
        .as_str()
        .is_some_and(|s| !s.eq_ignore_ascii_case(&sha))
    {
        return Err(ToolError::TargetChanged);
    }
    Ok(sha)
}

pub(super) fn read_lines(root: Arc<dyn Workspace>, args: &Value) -> Result<Value, ToolError> {
    let path = args["path"].as_str().ok_or(ToolError::InvalidArguments)?;
    let (dir, name) = parent(root, path, false)?;
    let text = read_text(&mut dir.open(name)?)?;
    let sha = revision(&text, args)?;
    let start = args["start_line"].as_u64().unwrap_or(1) as usize;
    let limit = args["limit"].as_u64().unwrap_or(100) as usize;
    let mut count = 0;
    let mut page = String::new();
    let mut next = None;
    for line in text.split_inclusive('\n').skip(start - 1) {
        if count == limit || page.len() + line.len() > PAGE_BYTES {
            if count == 0 {
                return Err(ToolError::ReadLimitExceeded);
            }
            next = Some(start + count);
            break;
        }
        page.push_str(line);
        count += 1;
    }
    Ok(json!({"text":page,"start_line":start,"line_count":count,"next_line":next,"sha256":sha}))
}

pub(super) fn search(
    root: Arc<dyn Workspace>,
    args: &Value,
    ctx: &mcp_registry::TaskContext,
) -> Result<Value, ToolError> {
    let paths = args["paths"]
        .as_array()
        .ok_or(ToolError::InvalidArguments)?;
    let query = args["query"].as_str().ok_or(ToolError::InvalidArguments)?;
    if query.contains(['\n', '\r']) {
        return Err(ToolError::InvalidArguments);
    }
    let mut remaining = args["limit"].as_u64().unwrap_or(32);
    let mut files = Vec::new();
    let mut truncated = false;
    for path in paths {
        if ctx.cancelled() {
            return Err(ToolError::Cancelled);
        }
        let path = path.as_str().ok_or(ToolError::InvalidArguments)?;
        let (dir, name) = parent(root.clone(), path, false)?;
        let text = read_text(&mut dir.open(name)?)?;
        // Validate the entire request even when the global match quota is full.
        if truncated {
            continue;
        }
        let mut matches = Vec::new();
        for (i, line) in text.lines().enumerate() {
            if i % 256 == 0 && ctx.cancelled() {
                return Err(ToolError::Cancelled);
            }
            let Some(at) = line.find(query) else { continue };
            if remaining == 0 {
                truncated = true;
                break;
            }
            remaining -= 1;
            let before = &line[..at];
            let after = &line[at + query.len()..];
            let start = before.char_indices().rev().nth(79).map_or(0, |v| v.0);
            let end = after
                .char_indices()
                .nth(80)
                .map_or(line.len(), |v| at + query.len() + v.0);
            matches.push(json!({"line":i+1,"column":before.chars().count()+1,
                "snippet":&line[start..end],"clipped":start>0||end<line.len()}));
        }
        if !matches.is_empty() {
            files.push(json!({"path":path,"sha256":digest(&text),"matches":matches}));
        }
    }
    Ok(json!({"files":files,"truncated":truncated}))
}

pub(super) fn replace(
    root: Arc<dyn Workspace>,
    args: &Value,
    ctx: &mcp_registry::TaskContext,
) -> Result<Value, ToolError> {
    let required = |key: &str| args[key].as_str().ok_or(ToolError::InvalidArguments);
    let path = required("path")?;
    let old = required("old_text")?;
    let new = required("new_text")?;
    let dry_run = args["dry_run"].as_bool().unwrap_or(true);
    if old.is_empty() || old == new || args["expected_sha256"].as_str().is_none() {
        return Err(ToolError::InvalidArguments);
    }
    let (dir, name) = parent(root, path, false)?;
    // Lock and verify the handle that will be written. Never truncate on open.
    let mut file = if dry_run {
        dir.open(name)?
    } else {
        let f = dir.edit(name)?;
        f.try_lock().map_err(|_| ToolError::ResourceBusy)?;
        f
    };
    let mut text = read_text(&mut file)?;
    let previous = revision(&text, args)?;
    let at = text.find(old).ok_or(ToolError::EditConflict)?;
    // Inspect the last occurrence too, so overlapping matches are ambiguous.
    if text.rfind(old) != Some(at) {
        return Err(ToolError::EditConflict);
    }
    if text.len() - old.len() + new.len() > super::MAX_BYTES as usize {
        return Err(ToolError::ReadLimitExceeded);
    }
    let prefix = &text[..at];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let column = prefix
        .rsplit('\n')
        .next()
        .unwrap_or_default()
        .chars()
        .count()
        + 1;
    text.replace_range(at..at + old.len(), new);
    let sha = digest(&text);
    if !dry_run {
        file.rewind().map_err(|_| ToolError::PathDenied)?;
        if ctx.cancelled() {
            return Err(ToolError::Cancelled);
        }
        super::write(file, text.as_bytes())?;
    }
    Ok(
        json!({"applied":!dry_run,"previous_sha256":previous,"sha256":sha,"line":line,"column":column,"bytes":text.len()}),
    )
}
