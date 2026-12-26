use super::*;
use std::{
    fs::OpenOptions,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::Threading::*,
};

fn token() -> Result<OwnedHandle> {
    // SAFETY: both output handles are checked before transferring ownership.
    unsafe {
        let mut process = null_mut();
        check(
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_QUERY | TOKEN_DUPLICATE,
                &mut process,
            ) != 0,
        )?;
        let process = OwnedHandle::from_raw_handle(process);
        let mut copy = null_mut();
        check(DuplicateToken(process.as_raw_handle(), SecurityImpersonation, &mut copy) != 0)?;
        Ok(OwnedHandle::from_raw_handle(copy))
    }
}

pub fn harden_identity() -> Result<()> {
    let token = token()?;
    // Reject privileged service accounts even if their dangerous privileges are disabled.
    let mut data = [0u64; 512];
    let mut size = 0;
    // SAFETY: the aligned buffer is larger than TOKEN_PRIVILEGES and length is checked.
    unsafe {
        check(
            GetTokenInformation(
                token.as_raw_handle(),
                TokenPrivileges,
                data.as_mut_ptr().cast(),
                size_of_val(&data) as u32,
                &mut size,
            ) != 0,
        )?;
        let privs = &*data.as_ptr().cast::<TOKEN_PRIVILEGES>();
        let count = privs.PrivilegeCount as usize;
        check(count <= (size as usize).saturating_sub(4) / size_of::<LUID_AND_ATTRIBUTES>())?;
        for p in std::slice::from_raw_parts(privs.Privileges.as_ptr(), count) {
            // SeTakeOwnership, SeBackup, SeRestore, SeDebug, SeImpersonate.
            check(!matches!(p.Luid.LowPart, 9 | 17 | 18 | 20 | 29))?;
        }
    }
    Ok(())
}

// The Windows servicing identity owns protected System32 executables.
fn trusted_installer(owner: PSID) -> bool {
    let mut sid = null_mut();
    let name = windows_sys::w!("S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464");
    // SAFETY: owner is live until the enclosing descriptor is freed.
    unsafe {
        if ConvertStringSidToSidW(name, &mut sid) == 0 {
            return false;
        }
        let matches = EqualSid(owner, sid) != 0;
        LocalFree(sid);
        matches
    }
}

fn access(file: &File, kind: Kind) -> Result<()> {
    let token = token()?;
    let mapping = GENERIC_MAPPING {
        GenericRead: FILE_GENERIC_READ,
        GenericWrite: FILE_GENERIC_WRITE,
        GenericExecute: FILE_GENERIC_EXECUTE,
        GenericAll: FILE_ALL_ACCESS,
    };
    let mut descriptor = null_mut();
    let mut owner = null_mut();
    let mut privileges = [0u64; 128];
    let mut len = size_of_val(&privileges) as u32;
    let (mut granted, mut allowed) = (0, 0);
    // SAFETY: AccessCheck sees a live descriptor from the opened handle, including
    // inherited ACEs. LocalFree releases that descriptor on success and failure.
    unsafe {
        check(
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            ) == 0,
        )?;
        let trusted = !owner.is_null()
            && (IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0
                || IsWellKnownSid(owner, WinLocalSystemSid) != 0
                || (matches!(kind, Kind::Program | Kind::ProgramDirectory)
                    && trusted_installer(owner)));
        const MAXIMUM_ALLOWED: u32 = 0x02000000;
        let ok = AccessCheck(
            descriptor,
            token.as_raw_handle(),
            MAXIMUM_ALLOWED,
            &mapping,
            privileges.as_mut_ptr().cast(),
            &mut len,
            &mut granted,
            &mut allowed,
        );
        LocalFree(descriptor);
        check(ok != 0 && allowed != 0 && (kind == Kind::Directory || trusted))?;
    }
    let mut denied = DELETE | WRITE_DAC | WRITE_OWNER | FILE_WRITE_ATTRIBUTES | FILE_WRITE_EA;
    denied |= match kind {
        Kind::Directory => FILE_DELETE_CHILD,
        Kind::LogRoot | Kind::ProgramDirectory => {
            FILE_DELETE_CHILD | FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY
        }
        Kind::Config | Kind::Program => FILE_WRITE_DATA | FILE_APPEND_DATA,
        Kind::Log => FILE_WRITE_DATA,
    };
    check(granted & denied == 0)
}

pub fn open(path: &Path, kind: Kind) -> Result<(File, Identity)> {
    let mut flags = FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS;
    let rights = READ_CONTROL
        | FILE_READ_ATTRIBUTES
        | SYNCHRONIZE
        | match kind {
            Kind::Directory | Kind::LogRoot | Kind::ProgramDirectory => 0,
            Kind::Config | Kind::Program => FILE_READ_DATA,
            Kind::Log => {
                flags |= FILE_FLAG_WRITE_THROUGH;
                FILE_APPEND_DATA
            }
        };
    let file = OpenOptions::new()
        .access_mode(rights)
        .custom_flags(flags)
        .open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file and info are valid throughout the call.
    check(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0)?;
    check(info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0)?;
    check(
        if matches!(
            kind,
            Kind::Directory | Kind::LogRoot | Kind::ProgramDirectory
        ) {
            file.metadata()?.is_dir()
        } else {
            file.metadata()?.is_file() && (kind == Kind::Program || info.nNumberOfLinks == 1)
        },
    )?;
    access(&file, kind)?;
    let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    check(index != 0)?;
    Ok((file, Identity(info.dwVolumeSerialNumber as u64, index)))
}
