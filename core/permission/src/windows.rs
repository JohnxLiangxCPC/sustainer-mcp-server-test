use super::*;
use std::{
    fs::OpenOptions,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Prefix,
};
use windows_sys::Win32::Storage::FileSystem::*;

fn open(path: &Path, dir: bool) -> Result<(File, FileId)> {
    access(path, dir, FILE_GENERIC_READ)
}
fn access(path: &Path, dir: bool, rights: u32) -> Result<(File, FileId)> {
    let mut options = OpenOptions::new();
    if dir {
        options.access_mode(FILE_READ_ATTRIBUTES);
    } else {
        options.access_mode(rights);
    }
    let f = options
        .share_mode(if rights == FILE_GENERIC_READ {
            FILE_SHARE_READ | FILE_SHARE_WRITE
        } else {
            FILE_SHARE_READ
        })
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| PathDenied)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: f owns a live handle, and info receives a fixed-size result.
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0 {
        return Err(PathDenied);
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Protected);
    }
    let m = f.metadata().map_err(|_| PathDenied)?;
    if (dir && !m.is_dir()) || (!dir && (!m.is_file() || info.nNumberOfLinks != 1)) {
        return Err(PathDenied);
    }
    let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    if index == 0 {
        return Err(PathDenied);
    }
    Ok((f, FileId(info.dwVolumeSerialNumber as u64, index)))
}

fn chain(path: &Path) -> Result<Vec<(File, FileId)>> {
    if !matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)))
    {
        return Err(PathDenied);
    }
    let mut dirs = Vec::new();
    for parent in path
        .ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .filter(|p| p.is_absolute())
    {
        dirs.push(open(parent, true)?);
    }
    Ok(dirs)
}
pub fn directory(path: &Path) -> Result<(File, FileId)> {
    chain(path)?.pop().ok_or(PathDenied)
}
pub fn file(root: &Root, path: &Path) -> Result<(File, FileId)> {
    // Keep every parent open without delete sharing through the final open.
    let _pin = &root.handle;
    for c in path.components() {
        let part = c.as_os_str().to_str().ok_or(PathDenied)?;
        let stem = part
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_uppercase();
        if part.ends_with([' ', '.'])
            || matches!(
                stem.as_str(),
                "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$"
            )
            || ["COM", "LPT"].iter().any(|prefix| {
                stem.strip_prefix(prefix)
                    .is_some_and(|s| s.chars().count() == 1 && "0123456789¹²³".contains(s))
            })
        {
            return Err(PathDenied);
        }
    }
    let mut handles = chain(&root.path)?;
    if handles.last().map(|p| p.1) != Some(root.id) {
        return Err(PathDenied);
    }
    let mut full = root.path.clone();
    for part in path.parent().ok_or(PathDenied)?.components() {
        full.push(part);
        handles.push(open(&full, true)?);
    }
    open(&root.path.join(path), false)
}

fn pin(root: &Root) -> Result<Vec<(File, FileId)>> {
    let pins = chain(&root.path)?;
    if pins.last().map(|t| t.1) != Some(root.id) {
        return Err(Protected);
    }
    Ok(pins)
}
pub(super) fn create(root: &Root, name: &str) -> Result<File> {
    let _pins = pin(root)?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(root.path.join(name))
        .map_err(|_| PathDenied)
}
pub(super) fn edit(root: &Root, name: &str) -> Result<File> {
    let _pins = pin(root)?;
    Ok(access(
        &root.path.join(name),
        false,
        FILE_GENERIC_READ | FILE_GENERIC_WRITE,
    )?
    .0)
}
pub(super) fn move_file(root: &Root, name: &str, dest: &str) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let _pins = pin(root)?;
    let (file, _) = access(&root.path.join(name), false, FILE_GENERIC_READ | DELETE)?;
    let path: Vec<u16> = root.path.join(dest).as_os_str().encode_wide().collect();
    let bytes = path.len() * 2;
    let len = size_of::<FILE_RENAME_INFO>() + bytes;
    let mut data = vec![0u64; len.div_ceil(8)];
    // SAFETY: aligned allocation covers the flexible name field. Zeroed flags
    // forbid replacement. Rename is tied to the validated source handle.
    unsafe {
        let info = data.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        (*info).FileNameLength = bytes as u32;
        std::ptr::copy_nonoverlapping(
            path.as_ptr(),
            std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(),
            path.len(),
        );
        if SetFileInformationByHandle(
            file.as_raw_handle(),
            FileRenameInfo,
            info.cast(),
            len as u32,
        ) == 0
        {
            return Err(PathDenied);
        }
    }
    Ok(())
}

pub(super) fn child(root: &Root, name: &str, create: bool) -> Result<(File, FileId)> {
    let _parents = pin(root)?;
    let path = root.path.join(name);
    if create
        && let Err(e) = std::fs::create_dir(&path)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(PathDenied);
    }
    open(&path, true)
}
