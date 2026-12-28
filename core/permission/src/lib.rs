//! Apply the local allowlist before probing capabilities or opening requested files.
mod workspace;
use mcp_config::{Backend, Config};
use mcp_registry::Program;
use mcp_registry::{FileId, Input, Request, Tool, ToolError, ToolRegistry, ValidatedArgs};
use std::{
    collections::{BTreeMap, HashSet},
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

#[derive(Debug)]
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

pub fn verify_program(exe: &Path, cwd: &Path, logs: &Path) -> Result<()> {
    let parent = exe.parent().ok_or(PathDenied)?;
    disjoint(parent, logs)?;
    disjoint(cwd, logs)?;
    let meta = std::fs::symlink_metadata(exe).map_err(|_| PathDenied)?;
    if !meta.is_file() {
        return Err(PathDenied);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        for p in exe.ancestors().chain(cwd.ancestors()) {
            let m = p.symlink_metadata().map_err(|_| PathDenied)?;
            if m.uid() != 0 || m.mode() & 0o022 != 0 {
                return Err(PathDenied);
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0
            || !exe
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
        {
            return Err(PathDenied);
        }
    }
    Ok(())
}

pub struct Policy {
    workspace: Option<Arc<Root>>,
    shells: BTreeMap<String, Arc<Program>>,
    terminal_path: Vec<PathBuf>,
    commands: BTreeMap<String, Arc<Program>>,
    applications: BTreeMap<String, Arc<Program>>,
    programs: Arc<[PathBuf]>,
    allowed: BTreeMap<String, Arc<dyn Tool>>,
    roots: Vec<Root>,
    shared_roots: HashSet<FileId>,
    limit: usize,
    logs: PathBuf,
}

impl Policy {
    pub fn build(cfg: &Config, registry: &ToolRegistry) -> Result<Self> {
        let c = &cfg.modules.common;
        let mut policy = Self {
            workspace: None,
            shared_roots: HashSet::new(),
            shells: Default::default(),
            terminal_path: Default::default(),
            commands: Default::default(),
            applications: Default::default(),
            programs: c.desktop_programs.clone().into(),
            allowed: BTreeMap::new(),
            roots: Vec::new(),
            limit: 0,
            logs: cfg.logging.directory.clone(),
        };
        if !c.enabled {
            return Ok(policy);
        }
        if c.functions
            .iter()
            .any(|f| f == "filesystem.project.apply_changes")
            && !c.functions.iter().any(|f| f == "filesystem.file.replace")
        {
            return Err(PathDenied);
        }
        for name in &c.functions {
            let id = format!("common.{name}");
            let key = id.replace('.', "__");
            let tool = registry
                .get(&key)
                .filter(|t| t.spec().id == id)
                .ok_or(ToolError::UnknownTool)?;
            if let Input::Operation(op) = tool.spec().input
                && op.process()
            {
                let (profiles, allowed) = if op == mcp_registry::Operation::Run {
                    (&c.commands, &mut policy.commands)
                } else {
                    if !c.isolated_desktop {
                        return Err(PathDenied);
                    }
                    (&c.applications, &mut policy.applications)
                };
                if profiles.is_empty() {
                    return Err(PathDenied);
                }
                for (key, p) in profiles {
                    verify_program(&p.executable, &p.working_directory, &policy.logs)?;
                    allowed.insert(
                        key.clone(),
                        Arc::new(Program {
                            executable: p.executable.clone(),
                            cwd: p.working_directory.clone(),
                            args: p.args.clone(),
                            timeout: std::time::Duration::from_secs(p.timeout_secs),
                        }),
                    );
                }
            }
            if matches!(tool.spec().input,Input::Operation(op) if op.terminal())
                && policy.shells.is_empty()
            {
                if !c.isolated_terminal || c.terminal_shells.is_empty() {
                    return Err(PathDenied);
                }
                let root = c.workspace_root.as_ref().ok_or(PathDenied)?;
                for (name, exe) in &c.terminal_shells {
                    let dir = exe.parent().ok_or(PathDenied)?;
                    verify_program(exe, dir, &policy.logs)?;
                    disjoint(root, dir)?;
                    policy.shells.insert(
                        name.clone(),
                        Arc::new(Program {
                            executable: exe.clone(),
                            cwd: dir.into(),
                            args: vec![],
                            timeout: std::time::Duration::ZERO,
                        }),
                    );
                }
                for dir in &c.terminal_path {
                    disjoint(root, dir)?;
                    disjoint(dir, &policy.logs)?;
                }
                policy.terminal_path = c.terminal_path.clone();
            }
            if (tool.spec().input == Input::Screen
                || matches!(tool.spec().input,Input::Operation(op) if !op.process() && !op.workspace()))
                && cfg.platform.desktop.backend == Backend::None
            {
                continue;
            }
            if let Input::Operation(op) = tool.spec().input
                && !op.process()
                && !op.workspace()
                && op.mutates()
                && (!c.isolated_desktop || policy.programs.is_empty())
            {
                return Err(PathDenied);
            }
            if matches!(tool.spec().input,Input::Operation(op) if op.workspace())
                && policy.workspace.is_none()
            {
                let path = c.workspace_root.as_ref().ok_or(PathDenied)?;
                disjoint(path, &policy.logs)?;
                for program in c.commands.values().chain(c.applications.values()) {
                    disjoint(path, &program.working_directory)?;
                    disjoint(path, program.executable.parent().ok_or(PathDenied)?)?;
                }
                for exe in &c.desktop_programs {
                    disjoint(path, exe.parent().ok_or(PathDenied)?)?;
                }
                let (handle, id) = directory(path)?;
                policy.workspace = Some(Arc::new(Root {
                    path: path.clone(),
                    handle,
                    id,
                }));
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
        // Evaluate both directions by native identity once all roots are pinned.
        // An ancestor read root conservatively shares the entire workspace lock.
        if let Some(work) = &policy.workspace {
            for root in &policy.roots {
                if contains(&root.path, work.id)? || contains(&work.path, root.id)? {
                    policy.shared_roots.insert(root.id);
                }
            }
        }
        Ok(policy)
    }

    #[cfg(windows)]
    pub fn installations(&self) -> impl Iterator<Item = &Arc<Program>> {
        self.commands
            .values()
            .chain(self.applications.values())
            .chain(self.shells.values())
    }

    /// Only names from the resolved policy may be advertised to the model.
    pub fn choices(&self, input: Input) -> Option<(&'static str, Vec<&str>)> {
        use mcp_registry::Operation::*;
        let (key, profiles) = match input {
            Input::Operation(SessionCreate) => ("shell", &self.shells),
            Input::Operation(Run) => ("profile", &self.commands),
            Input::Operation(Launch | Status) => ("profile", &self.applications),
            _ => return None,
        };
        Some((key, profiles.keys().map(String::as_str).collect()))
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
        let (path, root_index) = match req {
            Request::Screen => return Ok(ValidatedArgs::Screen),
            Request::Operation(op, args) if op.terminal() => {
                let root = self.workspace.as_ref().ok_or(PathDenied)?;
                root.verify()?;
                let shell = if op == mcp_registry::Operation::SessionCreate {
                    let p = self
                        .shells
                        .get(args["shell"].as_str().ok_or(PathDenied)?)
                        .ok_or(PathDenied)?
                        .clone();
                    verify_program(&p.executable, &p.cwd, &self.logs)?;
                    Some(p)
                } else {
                    None
                };
                return Ok(ValidatedArgs::Terminal {
                    op,
                    args,
                    root: root.clone(),
                    shell,
                    path: self.terminal_path.clone(),
                });
            }
            Request::Operation(op, args) if op.workspace() => {
                let root = self.workspace.as_ref().ok_or(PathDenied)?;
                root.verify()?;
                if op == mcp_registry::Operation::ProjectCreate {
                    // Validate every component before creating even the first directory.
                    let path = args["path"].as_str().ok_or(PathDenied)?;
                    for name in path.split('/') {
                        workspace::validate(name)?;
                    }
                }
                for key in ["name", "destination"] {
                    if let Some(name) = args[key].as_str() {
                        workspace::validate(name)?;
                    }
                }
                return Ok(ValidatedArgs::Workspace {
                    op,
                    args,
                    root: root.clone(),
                });
            }
            Request::Operation(op, args) if op.process() => {
                let name = args["profile"]
                    .as_str()
                    .ok_or(ToolError::InvalidArguments)?;
                let profiles = if op == mcp_registry::Operation::Run {
                    &self.commands
                } else {
                    &self.applications
                };
                let profile = profiles.get(name).ok_or(PathDenied)?.clone();
                verify_program(&profile.executable, &profile.cwd, &self.logs)?;
                return Ok(ValidatedArgs::Program {
                    op,
                    name: name.to_owned(),
                    profile,
                });
            }
            Request::Operation(op, args) => {
                use mcp_registry::Operation;
                if op == Operation::Actions {
                    let require = |step: Operation| {
                        self.allowed
                            .contains_key(&step.id().replace('.', "__"))
                            .then_some(())
                            .ok_or(PathDenied)
                    };
                    for step in args["actions"]
                        .as_array()
                        .ok_or(ToolError::InvalidArguments)?
                    {
                        require(Operation::batch_action(step).ok_or(ToolError::InvalidArguments)?)?;
                    }
                    if args["capture_after"] == true {
                        require(Operation::Capture)?;
                    }
                }
                return Ok(ValidatedArgs::Desktop {
                    op,
                    args,
                    programs: self.programs.clone(),
                });
            }
            Request::File { path, root_index } => (path, root_index),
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
            overlaps_workspace: self.shared_roots.contains(&root.id),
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
            workspace: None,
            shared_roots: HashSet::new(),
            shells: Default::default(),
            terminal_path: Default::default(),
            commands: Default::default(),
            applications: Default::default(),
            programs: Default::default(),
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
