use super::*;
use std::{
    fs::OpenOptions,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
};

pub fn harden_identity() -> Result<()> {
    // SAFETY: no pointers are passed. no_new_privs is inherited by worker threads.
    check(unsafe {
        libc::getuid() != 0
            && libc::geteuid() == libc::getuid()
            && libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
    })?;
    let status = std::fs::read_to_string("/proc/self/status")?;
    for field in ["CapEff:", "CapPrm:", "CapAmb:", "CapInh:"] {
        let value = status
            .lines()
            .find_map(|l| l.strip_prefix(field))
            .ok_or(Unavailable)?;
        check(u64::from_str_radix(value.trim(), 16) == Ok(0))?;
    }
    Ok(())
}

pub fn open(path: &Path, kind: Kind) -> Result<(File, Identity)> {
    let mut opts = OpenOptions::new();
    let mut flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
    match kind {
        Kind::Directory | Kind::LogRoot => {
            opts.read(true);
            flags |= libc::O_DIRECTORY | libc::O_PATH;
        }
        Kind::Config => {
            opts.read(true);
        }
        Kind::Log => {
            opts.append(true);
        }
    }
    let f = opts.custom_flags(flags).open(path)?;
    let m = f.metadata()?;
    check(m.uid() == 0)?;
    match kind {
        // The POSIX ACL mask is included in the group mode bits.
        Kind::Directory | Kind::LogRoot => check(m.is_dir() && m.mode() & 0o022 == 0)?,
        Kind::Config => check(m.is_file() && m.nlink() == 1 && m.mode() & 0o022 == 0)?,
        Kind::Log => {
            check(m.is_file() && m.nlink() == 1 && m.mode() & 0o002 == 0)?;
            let mut flags: libc::c_long = 0;
            // SAFETY: the ioctl writes file flags into an aligned, live buffer.
            check(unsafe { libc::ioctl(f.as_raw_fd(), libc::FS_IOC_GETFLAGS, &mut flags) } == 0)?;
            const FS_APPEND_FL: libc::c_long = 0x20;
            check(flags & FS_APPEND_FL != 0)?;
        }
    }
    Ok((f, Identity(m.dev(), m.ino())))
}
