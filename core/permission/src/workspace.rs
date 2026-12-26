use super::*;
use mcp_registry::{TaskContext, Workspace, WorkspaceEntry};

pub(super) fn validate(name: &str) -> Result<()> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_uppercase();
    if name.is_empty()
        || name.len() > 255
        || name.starts_with('.')
        || name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|c| c.is_control() || "\\/:*?\"<>|".contains(c))
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        || ["COM", "LPT"].iter().any(|s| {
            stem.strip_prefix(s)
                .is_some_and(|t| t.chars().count() == 1 && "0123456789¹²³".contains(t))
        })
    {
        return Err(PathDenied);
    }
    Ok(())
}

impl Root {
    pub(super) fn verify(&self) -> Result<()> {
        if directory(&self.path)?.1 != self.id {
            return Err(Protected);
        }
        Ok(())
    }
    fn anchored(&self) -> PathBuf {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            PathBuf::from(format!("/proc/self/fd/{}", self.handle.as_raw_fd()))
        }
        #[cfg(windows)]
        {
            self.path.clone()
        }
    }
}
impl Workspace for Root {
    fn path(&self) -> &Path {
        &self.path
    }
    fn child(&self, name: &str, create: bool) -> Result<Arc<dyn Workspace>> {
        validate(name)?;
        self.verify()?;
        let (handle, id) = os::child(self, name, create)?;
        let root = Root {
            path: self.path.join(name),
            handle,
            id,
        };
        root.verify()?;
        Ok(Arc::new(root))
    }
    fn create(&self, name: &str) -> Result<File> {
        validate(name)?;
        self.verify()?;
        os::create(self, name)
    }
    fn edit(&self, name: &str) -> Result<File> {
        validate(name)?;
        self.verify()?;
        os::edit(self, name)
    }
    fn move_file(&self, name: &str, destination: &str) -> Result<()> {
        validate(name)?;
        validate(destination)?;
        self.verify()?;
        os::move_file(self, name, destination)
    }

    fn open(&self, name: &str) -> Result<File> {
        validate(name)?;
        self.verify()?;
        Ok(os::file(self, Path::new(name))?.0)
    }

    fn entries(
        &self,
        ctx: &TaskContext,
        remaining: &mut usize,
    ) -> Result<(Vec<(String, WorkspaceEntry)>, bool)> {
        self.verify()?;
        let mut entries = Vec::new();
        let mut truncated = false;
        for item in std::fs::read_dir(self.anchored()).map_err(|_| PathDenied)? {
            if ctx.cancelled() {
                return Err(ToolError::Cancelled);
            }
            if *remaining == 0 {
                truncated = true;
                break;
            }
            *remaining -= 1;
            let item = item.map_err(|_| PathDenied)?;
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            let ty = item.file_type().map_err(|_| PathDenied)?;
            let entry = if ty.is_dir() && self.child(&name, false).is_ok() {
                WorkspaceEntry::Directory
            } else if ty.is_file() {
                let Ok(file) = self.open(&name) else { continue };
                WorkspaceEntry::File(file.metadata().map_err(|_| PathDenied)?.len())
            } else {
                continue;
            };
            entries.push((name, entry));
        }
        self.verify()?;
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Ok((entries, truncated))
    }

    fn list(&self, query: &str, ctx: &TaskContext) -> Result<(Vec<(String, u64)>, bool)> {
        self.verify()?;
        let query = query.to_lowercase();
        let mut entries = Vec::new();
        let mut truncated = false;
        for (index, item) in std::fs::read_dir(self.anchored())
            .map_err(|_| PathDenied)?
            .enumerate()
        {
            if ctx.cancelled() {
                return Err(ToolError::Cancelled);
            }
            if index >= 4096 {
                truncated = true;
                break;
            }
            let item = item.map_err(|_| PathDenied)?;
            if !item.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            if !name.to_lowercase().contains(&query) {
                continue;
            }
            let Ok(f) = self.open(&name) else { continue };
            if entries.len() == 256 {
                truncated = true;
                break;
            }
            entries.push((name, f.metadata().map_err(|_| PathDenied)?.len()));
        }
        self.verify()?;
        entries.sort_unstable();
        Ok((entries, truncated))
    }
}
