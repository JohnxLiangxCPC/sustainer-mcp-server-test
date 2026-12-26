//! Enroll the suspended child before its first instruction can spawn another process.
use super::{Command, Group, ProgramFailed, ToolError};
use std::{
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    ptr::null,
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Diagnostics::ToolHelp::*, JobObjects::*, Threading::*},
};

pub(super) fn spawn(cmd: &mut Command) -> Result<Group, ToolError> {
    // SAFETY: every non-null, non-sentinel native handle has a single RAII owner.
    unsafe {
        let raw = CreateJobObjectW(null(), null());
        if raw.is_null() {
            return Err(ProgramFailed);
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of_val(&limits) as u32,
        ) == 0
        {
            return Err(ProgramFailed);
        }
        let child = cmd
            .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
            .spawn()
            .map_err(|_| ProgramFailed)?;
        let group = Group { child, _job: job };
        if AssignProcessToJobObject(raw, group.child.as_raw_handle()) == 0 {
            return Err(ProgramFailed);
        }
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Err(ProgramFailed);
        }
        let _snapshot = OwnedHandle::from_raw_handle(snap);
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut more = Thread32First(snap, &mut entry);
        while more != 0 {
            if entry.th32OwnerProcessID == group.child.id() {
                let handle = OpenThread(
                    THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
                    0,
                    entry.th32ThreadID,
                );
                if handle.is_null() {
                    return Err(ProgramFailed);
                }
                let _thread = OwnedHandle::from_raw_handle(handle);
                if GetProcessIdOfThread(handle) != group.child.id() || ResumeThread(handle) != 1 {
                    return Err(ProgramFailed);
                }
                return Ok(group);
            }
            more = Thread32Next(snap, &mut entry);
        }
        Err(ProgramFailed)
    }
}
