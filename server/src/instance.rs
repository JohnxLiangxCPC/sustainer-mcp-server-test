#[cfg(target_os = "linux")]
pub fn acquire() -> std::io::Result<std::os::unix::net::UnixListener> {
    use std::os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixListener},
    };
    // An abstract socket has no filesystem entry to clean up.
    UnixListener::bind_addr(&SocketAddr::from_abstract_name(b"sustainer-mcp-server")?)
}

#[cfg(windows)]
pub fn acquire() -> std::io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
        System::Threading::CreateMutexW,
    };
    let name: Vec<_> = "Local\\SustainerMcpWorkstation\0".encode_utf16().collect();
    // SAFETY: name is nul-terminated and the returned reference is owned until shutdown.
    unsafe {
        let raw = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if raw.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let status = GetLastError();
        let handle = OwnedHandle::from_raw_handle(raw);
        if status == ERROR_ALREADY_EXISTS {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        Ok(handle)
    }
}

#[test]
fn duplicate_launch_is_refused_until_drop() {
    let guard = acquire().unwrap();
    assert!(acquire().is_err());
    drop(guard);
    assert!(acquire().is_ok());
}
