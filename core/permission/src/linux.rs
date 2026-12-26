use super::*;
use std::{
    ffi::CString,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
};

fn open(fd: i32, path: &Path, dir: bool) -> Result<(File, FileId)> {
    let name = CString::new(path.as_os_str().as_bytes()).map_err(|_| PathDenied)?;
    // SAFETY: open_how is an integer-only kernel structure and reserved bits must be zero.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_CLOEXEC
        | if dir {
            libc::O_PATH | libc::O_DIRECTORY
        } else {
            libc::O_RDONLY | libc::O_NOCTTY | libc::O_NONBLOCK
        }) as u64;
    how.resolve = libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_MAGICLINKS;
    if !dir {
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
    open(libc::AT_FDCWD, path, true)
}
pub fn file(root: &Root, path: &Path) -> Result<(File, FileId)> {
    open(root.handle.as_raw_fd(), path, false)
}
