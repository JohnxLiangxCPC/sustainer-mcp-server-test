//! Apply the local allowlist before probing capabilities or opening requested files.
use mcp_config::{Backend, Config};
use mcp_registry::{FileId, Input, Request, Tool, ToolError, ToolRegistry, ValidatedArgs};
use std::{
    collections::BTreeMap,
    fs::File,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod os;
#[cfg(windows)]
#[path = "windows.rs"]
mod os;

type Result<T> = std::result::Result<T, ToolError>;
use ToolError::{PathDenied, Protected};

fn directory(path: &Path) -> Result<(File, FileId)> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(PathDenied);
    }
    os::directory(path)
}

struct Root {
    path: PathBuf,
    id: FileId,
    handle: File,
}

fn contains(path: &Path, ancestor: FileId) -> Result<bool> {
    for p in path.ancestors().filter(|p| p.is_absolute()) {
        if directory(p)?.1 == ancestor {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Reject overlaps in either direction, including volume aliases.
pub fn disjoint(path: &Path, logs: &Path) -> Result<()> {
    if contains(path, directory(logs)?.1)? || contains(logs, directory(path)?.1)? {
        return Err(Protected);
    }
    Ok(())
}

pub struct Policy {
    allowed: BTreeMap<String, Arc<dyn Tool>>,
    roots: Vec<Root>,
    limit: usize,
    logs: PathBuf,
}

impl Policy {
    pub fn build(cfg: &Config, registry: &ToolRegistry) -> Result<Self> {
        let c = &cfg.modules.common;
        let mut policy = Self {
            allowed: BTreeMap::new(),
            roots: Vec::new(),
            limit: 0,
            logs: cfg.logging.directory.clone(),
        };
        if !c.enabled {
            return Ok(policy);
        }
        for name in &c.functions {
            let id = format!("common.{name}");
            let key = id.replace('.', "__");
            let tool = registry
                .get(&key)
                .filter(|t| t.spec().id == id)
                .ok_or(ToolError::UnknownTool)?;
            if tool.spec().input == Input::Screen && cfg.platform.desktop.backend == Backend::None {
                continue;
            }
            if tool.spec().input == Input::File && policy.roots.is_empty() {
                policy.limit = c.max_read_bytes.filter(|n| *n > 0).ok_or(PathDenied)?;
                if c.read_roots.is_empty() {
                    return Err(PathDenied);
                }
                for path in &c.read_roots {
                    disjoint(path, &policy.logs)?;
                    let (handle, id) = directory(path)?;
                    if policy.roots.iter().any(|r| r.id == id) {
                        return Err(PathDenied);
                    }
                    policy.roots.push(Root {
                        path: path.clone(),
                        id,
                        handle,
                    });
                }
            }
            if policy.allowed.insert(key, tool).is_some() {
                return Err(ToolError::UnknownTool);
            }
        }
        Ok(policy)
    }

    pub fn candidates(&self) -> impl Iterator<Item = &Arc<dyn Tool>> {
        self.allowed.values()
    }
    pub fn lookup(&self, name: &str) -> Result<Arc<dyn Tool>> {
        self.allowed
            .get(name)
            .cloned()
            .ok_or(ToolError::UnknownTool)
    }

    pub fn authorize(&self, req: Request) -> Result<ValidatedArgs> {
        let Request::File { path, root_index } = req else {
            return Ok(ValidatedArgs::Screen);
        };
        let index = match root_index {
            Some(i) => i,
            None if self.roots.len() == 1 => 0,
            None => return Err(ToolError::InvalidArguments),
        };
        let root = self.roots.get(index).ok_or(PathDenied)?;
        let rel = Path::new(&path);
        if rel.starts_with(&self.logs) {
            return Err(Protected);
        }
        if path.contains(['\0', ':'])
            || path
                .split(['/', '\\'])
                .any(|s| matches!(s, "" | "." | ".."))
            || rel.components().any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(PathDenied);
        }
        if directory(&root.path)?.1 != root.id {
            return Err(PathDenied);
        }
        let (file, identity) = os::file(root, rel)?;
        if file.metadata().map_err(|_| PathDenied)?.len() > self.limit as u64 {
            return Err(ToolError::ReadLimitExceeded);
        }
        Ok(ValidatedArgs::File {
            file,
            identity,
            limit: self.limit,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(dir: &Path) -> Policy {
        let path = dir.join("input");
        let logs = dir.join("logs");
        std::fs::create_dir(&path).unwrap();
        std::fs::create_dir(&logs).unwrap();
        let (handle, id) = directory(&path).unwrap();
        Policy {
            allowed: Default::default(),
            roots: vec![Root { path, id, handle }],
            limit: 6,
            logs,
        }
    }
    fn request(path: &str) -> Request {
        Request::File {
            path: path.into(),
            root_index: None,
        }
    }
    #[test]
    fn checks_size_and_identity_on_open_handle() {
        let dir = tempfile::tempdir().unwrap();
        let p = fixture(dir.path());
        let root = &p.roots[0].path;
        std::fs::write(root.join("bom.txt"), "R1,10k").unwrap();
        assert!(p.authorize(request("bom.txt")).is_ok());
        std::fs::write(root.join("large"), "R1,10k!").unwrap();
        assert_eq!(
            p.authorize(request("large")).unwrap_err(),
            ToolError::ReadLimitExceeded
        );
        std::fs::hard_link(root.join("bom.txt"), root.join("alias")).unwrap();
        for path in [
            "alias",
            "../input/bom.txt",
            "/etc/passwd",
            r"C:\secret",
            "file:stream",
            "./bom.txt",
        ] {
            assert!(p.authorize(request(path)).is_err());
        }
        assert_eq!(disjoint(dir.path(), &p.logs), Err(Protected));
        assert_eq!(disjoint(&p.logs, dir.path()), Err(Protected));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn substituted_root_and_external_links_are_denied() {
        let dir = tempfile::tempdir().unwrap();
        let p = fixture(dir.path());
        let root = &p.roots[0].path;
        std::fs::write(p.logs.join("secret"), "hidden").unwrap();
        std::os::unix::fs::symlink(p.logs.join("secret"), root.join("link")).unwrap();
        assert_eq!(p.authorize(request("link")).unwrap_err(), Protected);
        std::fs::rename(root, dir.path().join("old")).unwrap();
        std::fs::create_dir(root).unwrap();
        std::fs::write(root.join("file"), "new").unwrap();
        assert!(p.authorize(request("file")).is_err());
    }
}
