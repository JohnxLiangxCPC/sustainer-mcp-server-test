use super::*;
use std::{
    ffi::CString,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
};

fn open(fd: i32, path: &Path, dir: bool, flags: i32) -> Result<(File, FileId)> {
    let name = CString::new(path.as_os_str().as_bytes()).map_err(|_| PathDenied)?;
    // SAFETY: open_how is an integer-only kernel structure and reserved bits must be zero.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_CLOEXEC
        | if dir {
            libc::O_PATH | libc::O_DIRECTORY
        } else {
            flags | libc::O_NOCTTY | libc::O_NONBLOCK
        }) as u64;
    if flags & libc::O_CREAT != 0 {
        how.mode = 0o600;
    }
    how.resolve = libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_MAGICLINKS;
    if fd != libc::AT_FDCWD {
        how.resolve |= libc::RESOLVE_BENEATH | libc::RESOLVE_NO_XDEV;
    }
    // SAFETY: name and how live through the syscall. Only a fresh fd is adopted.
    let raw = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            fd,
            name.as_ptr(),
            &how,
            size_of_val(&how),
        )
    };
    if raw < 0 {
        // A forbidden alias may target protected data. Never follow it to classify it.
        return Err(match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ELOOP | libc::EXDEV) => Protected,
            _ => PathDenied,
        });
    }
    let file = unsafe { File::from_raw_fd(raw as i32) };
    let m = file.metadata().map_err(|_| PathDenied)?;
    if !dir && (!m.is_file() || m.nlink() != 1) {
        return Err(PathDenied);
    }
    Ok((file, FileId(m.dev(), m.ino())))
}
pub fn directory(path: &Path) -> Result<(File, FileId)> {
    open(libc::AT_FDCWD, path, true, 0)
}
pub fn file(root: &Root, path: &Path) -> Result<(File, FileId)> {
    open(root.handle.as_raw_fd(), path, false, libc::O_RDONLY)
}

pub(super) fn edit(root: &Root, name: &str) -> Result<File> {
    Ok(open(
        root.handle.as_raw_fd(),
        Path::new(name),
        false,
        libc::O_RDWR,
    )?
    .0)
}
pub(super) fn create(root: &Root, name: &str) -> Result<File> {
    Ok(open(
        root.handle.as_raw_fd(),
        Path::new(name),
        false,
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
    )?
    .0)
}
pub(super) fn move_file(root: &Root, name: &str, dest: &str) -> Result<()> {
    let (_file, _id) = file(root, Path::new(name))?;
    let from = CString::new(name).map_err(|_| PathDenied)?;
    let to = CString::new(dest).map_err(|_| PathDenied)?;
    let fd = root.handle.as_raw_fd();
    // SAFETY: the pinned directory and both single-component strings are live.
    if unsafe { libc::renameat2(fd, from.as_ptr(), fd, to.as_ptr(), libc::RENAME_NOREPLACE) } != 0 {
        return Err(PathDenied);
    }
    Ok(())
}

pub(super) fn child(root: &Root, name: &str, create: bool) -> Result<(File, FileId)> {
    let fd = root.handle.as_raw_fd();
    if create {
        let part = CString::new(name).map_err(|_| PathDenied)?;
        // SAFETY: name is one validated path component below a live directory.
        if unsafe { libc::mkdirat(fd, part.as_ptr(), 0o700) } != 0
            && std::io::Error::last_os_error().kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(PathDenied);
        }
    }
    open(fd, Path::new(name), true, 0)
}
