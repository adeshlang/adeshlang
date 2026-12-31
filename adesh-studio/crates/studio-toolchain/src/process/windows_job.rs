use std::{
    io,
    mem::{size_of, zeroed},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use tokio::process::Child;
use windows_sys::Win32::{
    Foundation::{INVALID_HANDLE_VALUE, HANDLE},
    System::{
        Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next},
        JobObjects::{AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject},
        Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME},
    },
};

pub struct Job(OwnedHandle);

impl Job {
    pub(crate) fn assign(&self, process: std::os::windows::io::RawHandle) -> io::Result<()> {
        // SAFETY: the caller keeps the process handle live during this assignment.
        if unsafe { AssignProcessToJobObject(self.0.as_raw_handle() as HANDLE, process as HANDLE) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn new() -> io::Result<Self> {
        // SAFETY: arguments match the Win32 layouts; every acquired handle gets an RAII owner.
        unsafe {
            let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if raw.is_null() { return Err(io::Error::last_os_error()); }
            let job = Self(OwnedHandle::from_raw_handle(raw));
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(raw, JobObjectExtendedLimitInformation, &limits as *const _ as *const _, size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }
    }

    pub fn adopt_and_resume(&self, child: &Child) -> io::Result<()> {
        let process = child.raw_handle().ok_or_else(|| io::Error::other("Child process has no handle"))?;
        let pid = child.id().ok_or_else(|| io::Error::other("Child process has no ID"))?;
        // SAFETY: child/job handles are live, structures have the required size, and
        // only the suspended child's primary thread is resumed after job assignment.
        unsafe {
            if AssignProcessToJobObject(self.0.as_raw_handle() as HANDLE, process as HANDLE) == 0 {
                return Err(io::Error::last_os_error());
            }
            let raw = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if raw == INVALID_HANDLE_VALUE { return Err(io::Error::last_os_error()); }
            let snapshot = OwnedHandle::from_raw_handle(raw);
            let mut entry: THREADENTRY32 = zeroed();
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            let mut found = Thread32First(snapshot.as_raw_handle() as HANDLE, &mut entry);
            while found != 0 {
                if entry.th32OwnerProcessID == pid {
                    let raw = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if raw.is_null() { return Err(io::Error::last_os_error()); }
                    let thread = OwnedHandle::from_raw_handle(raw);
                    if ResumeThread(thread.as_raw_handle() as HANDLE) == u32::MAX {
                        return Err(io::Error::last_os_error());
                    }
                    return Ok(());
                }
                found = Thread32Next(snapshot.as_raw_handle() as HANDLE, &mut entry);
            }
        }
        Err(io::Error::other("Suspended process thread was not found"))
    }

    pub fn terminate(&self) {
        // SAFETY: this live unnamed job exclusively owns this child and its descendants.
        unsafe { TerminateJobObject(self.0.as_raw_handle() as HANDLE, 1); }
    }

    #[cfg(test)]
    pub fn active_processes(&self) -> u32 {
        use windows_sys::Win32::System::JobObjects::{QueryInformationJobObject, JobObjectBasicAccountingInformation, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION};
        // SAFETY: this live job and the accounting structure match the queried information class.
        unsafe {
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = zeroed();
            assert_ne!(QueryInformationJobObject(self.0.as_raw_handle() as HANDLE, JobObjectBasicAccountingInformation,
                &mut info as *mut _ as *mut _, size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32, std::ptr::null_mut()), 0);
            info.ActiveProcesses
        }
    }
}
