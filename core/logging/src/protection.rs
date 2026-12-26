//! Deployment owns all paths. There are deliberately no create or removal APIs.
use crate::{Result, Unavailable};
use std::{
    fs::File,
    path::{Component, Path, PathBuf},
};

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod os;
#[cfg(windows)]
#[path = "windows.rs"]
mod os;

pub use os::harden_identity;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Directory,
    #[cfg(windows)]
    Program,
    #[cfg(windows)]
    ProgramDirectory,
    LogRoot,
    Config,
    Log,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity(pub u64, pub u64);

pub fn check(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(Unavailable) }
}

fn clean(path: &Path) -> Result<()> {
    check(
        path.is_absolute()
            && !path
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir)),
    )?;
    #[cfg(windows)]
    {
        use std::path::Prefix;
        check(
            matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_))),
        )?;
        check(
            path.components()
                .all(|c| !matches!(c,Component::Normal(n) if n.to_string_lossy().contains(':'))),
        )?;
    }
    Ok(())
}

fn directory(path: &Path) -> Result<Identity> {
    clean(path)?;
    let mut last = None;
    for parent in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if parent.is_absolute() {
            last = Some(os::open(parent, Kind::Directory)?.1);
        }
    }
    last.ok_or(Unavailable)
}

/// Use the deployment ACL checks for approved binaries, including Windows components.
#[cfg(windows)]
pub fn check_installation(exe: &Path, cwd: &Path) -> Result<()> {
    clean(exe)?;
    for path in [exe.parent().ok_or(Unavailable)?, cwd] {
        directory(path)?;
        os::open(path, Kind::ProgramDirectory)?;
    }
    os::open(exe, Kind::Program)?;
    Ok(())
}

pub fn read_config(path: &Path) -> Result<String> {
    use std::io::Read;
    clean(path)?;
    directory(path.parent().ok_or(Unavailable)?)?;
    let (mut file, _) = os::open(path, Kind::Config)?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}

pub trait Source: Send + Sync {
    fn verify(&self) -> Result<()>;
    fn file(&self, name: &str) -> Result<(File, Identity)>;
}

pub struct Tree {
    path: PathBuf,
    id: Identity,
    // A live handle prevents an unlinked directory identity being recycled.
    _directory: File,
}

impl Tree {
    pub fn new(path: PathBuf) -> Result<Self> {
        check(path.parent().is_some())?;
        let id = directory(&path)?;
        let (handle, actual) = os::open(&path, Kind::LogRoot)?;
        check(actual == id)?;
        Ok(Self {
            path,
            id,
            _directory: handle,
        })
    }
}
impl Source for Tree {
    fn verify(&self) -> Result<()> {
        check(
            directory(&self.path)? == self.id && os::open(&self.path, Kind::LogRoot)?.1 == self.id,
        )
    }
    fn file(&self, name: &str) -> Result<(File, Identity)> {
        let opened = os::open(&self.path.join(name), Kind::Log)?;
        self.verify()?;
        Ok(opened)
    }
}

#[cfg(test)]
impl Tree {
    pub(crate) fn check_substitution(&mut self, shadow: &Tree) {
        // Simulate a different, fully protected tree resolving at the pinned
        // location. Neither directory is moved or replaced on disk.
        assert!(self.id != shadow.id);
        let original = std::mem::replace(&mut self.path, shadow.path.clone());
        assert!(self.verify().is_err());
        assert!(self.file("audit.log").is_err());
        self.path = original;
        self.verify().unwrap();
    }
}
