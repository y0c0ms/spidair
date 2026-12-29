//! The Win32 Job Object calls behind `ProcessTree`. Each `unsafe` block states why its arguments are valid. Nothing
//! outside this module touches the FFI.

use std::mem::{size_of, zeroed};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, GetLastError, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, STILL_ACTIVE, SetHandleInformation,
};
use windows_sys::Win32::Globalization::{CP_ACP, CP_OEMCP, CPINFO, GetCPInfo, MultiByteToWideChar};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
};
use windows_sys::core::BOOL;

/// Whether a process with `pid` is running. A process that exited but still has an open handle (one a parent forgot to
/// close) opens fine and reports its exit code, so the exit code decides, not the open: only `STILL_ACTIVE` is alive. A
/// process this one may not open (`ERROR_ACCESS_DENIED`) counts as alive, like `EPERM` on Unix; any other open failure
/// (`ERROR_INVALID_PARAMETER`: no such process) is dead.
pub fn pid_alive(pid: u32) -> bool {
    // SAFETY: a plain call with no pointers; a null result means failure and the reason comes from GetLastError.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        // SAFETY: GetLastError takes no arguments and reads this thread's last error.
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    // SAFETY: `raw` is a fresh, non-null handle from OpenProcess that nothing else owns; OwnedHandle closes it once.
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut code = 0;
    // SAFETY: `process` is a live handle opened with query rights, and `code` is a valid out pointer for the call.
    let read = unsafe { GetExitCodeProcess(process.as_raw_handle(), &raw mut code) } != 0;
    read && code == STILL_ACTIVE.unsigned_abs()
}

/// The control handler [`set_console_event_hold`] installs: it answers every console control event (Ctrl+C, Ctrl+Break,
/// close, logoff, shutdown) as handled. A handler routine, unlike an ignore (`SetConsoleCtrlHandler(NULL, TRUE)`), is not
/// inherited by the processes this one starts, so their control events keep the default handling.
extern "system" fn answer_handled(_event: u32) -> BOOL {
    1
}

/// Installs ([`answer_handled`]) or removes the control handler. Errors are the OS's (no console, for one).
pub(crate) fn set_console_event_hold(hold: bool) -> std::io::Result<()> {
    // SAFETY: the handler is a plain function without pointer arguments; the call only registers or removes it.
    let done = unsafe { SetConsoleCtrlHandler(Some(answer_handled), BOOL::from(hold)) } != 0;
    if done {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Removes this process's Ctrl+C ignore (see [`crate::allow_ctrl_c`]).
pub(crate) fn allow_ctrl_c() -> std::io::Result<()> {
    // SAFETY: a NULL handler routine with FALSE only removes the ignore; no pointer is passed.
    if unsafe { SetConsoleCtrlHandler(None, 0) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// `bytes` read in the ANSI code page of the system.
pub(crate) fn ansi_text(bytes: &[u8]) -> String {
    page_text(CP_ACP, bytes)
}

/// `bytes` read in the OEM code page of the system.
pub(crate) fn oem_text(bytes: &[u8]) -> String {
    page_text(CP_OEMCP, bytes)
}

/// Whether both code pages of the system have one byte a character.
pub(crate) fn single_byte_pages() -> bool {
    [CP_ACP, CP_OEMCP].into_iter().all(|page| {
        // SAFETY: an all-zero CPINFO is valid (plain integers).
        let mut info: CPINFO = unsafe { zeroed() };
        // SAFETY: `info` is a valid out pointer for the call.
        unsafe { GetCPInfo(page, &raw mut info) != 0 && info.MaxCharSize == 1 }
    })
}

/// `bytes` read in `page`; what the page does not have is `U+FFFD` or a control character. As `from_utf8_lossy` when the system
/// refuses.
fn page_text(page: u32, bytes: &[u8]) -> String {
    let mut wide = vec![0u16; bytes.len()];
    let Ok(len) = i32::try_from(bytes.len()) else {
        return String::from_utf8_lossy(bytes).into_owned();
    };
    // SAFETY: both pointers are valid for `len` elements, and no code page gives more UTF-16 units than it has bytes. (A length
    // of 0 is refused by the call.)
    let written = unsafe { MultiByteToWideChar(page, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), len) };
    match usize::try_from(written) {
        Ok(written @ 1..) => String::from_utf16_lossy(&wide[..written]),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// `CREATE_NO_WINDOW`: a `taskkill` started from a GUI or service must not flash a console.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A new job with `KILL_ON_JOB_CLOSE`, with process `pid` assigned to it. `None` when any step fails; the job
/// handle is then closed (it holds no process, so closing it kills nothing).
pub(crate) fn job_with_child(pid: u32) -> Option<OwnedHandle> {
    let job = create_kill_on_close_job()?;
    let process = open_process(pid)?;
    // SAFETY: `job` and `process` are live handles owned by this function; the call only reads them.
    let assigned = unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) } != 0;
    assigned.then_some(job)
}

/// Terminates every process in the job (exit code 1). Errors are ignored.
pub(crate) fn terminate(job: &OwnedHandle) {
    // SAFETY: `job` is a live job handle owned by the caller; TerminateJobObject takes no pointers.
    let _ = unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
}

/// Whether the job has a process that runs; no when the system does not say.
pub(crate) fn has_processes(job: &OwnedHandle) -> bool {
    // SAFETY: an all-zero JOBOBJECT_BASIC_ACCOUNTING_INFORMATION is valid (plain integers).
    let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { zeroed() };
    let Ok(len) = u32::try_from(size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>()) else {
        return false;
    };
    // SAFETY: `job` is a live job handle, `info` is the struct of that class and `len` its size; the last pointer may be null.
    let read = unsafe {
        QueryInformationJobObject(
            job.as_raw_handle(),
            JobObjectBasicAccountingInformation,
            std::ptr::from_mut(&mut info).cast(),
            len,
            std::ptr::null_mut(),
        )
    } != 0;
    read && info.ActiveProcesses > 0
}

/// Takes the inherit flag from the standard handles. Errors are ignored: a handle that is none has no flag to lose.
pub(crate) fn keep_std_handles() {
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: a plain call with no pointers.
        let handle = unsafe { GetStdHandle(id) };
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
            // SAFETY: `handle` is a standard handle of this process, which stays open; the call changes its flag only.
            let _ = unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

/// Clears `KILL_ON_JOB_CLOSE` (the only limit we set), so processes left in the job survive its closing. Errors are
/// ignored.
pub(crate) fn clear_kill_on_close(job: &OwnedHandle) {
    let _ = set_limit_flags(job, 0);
}

/// `taskkill /T /F /PID <pid>`, waited. Best effort: the process may already be gone, and the error is ignored.
pub(crate) fn taskkill_tree(pid: u32) {
    let _ = Command::new(crate::system_program("taskkill.exe"))
        .args(["/T", "/F", "/PID"])
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

/// An unnamed job with default security and `KILL_ON_JOB_CLOSE` set. `None` when the job cannot be made or the flag
/// cannot be set (without the flag, closing the job would not kill the tree, so that is a failure too).
fn create_kill_on_close_job() -> Option<OwnedHandle> {
    // SAFETY: both arguments are null, which CreateJobObjectW accepts: default security, no name.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is a fresh, non-null handle from CreateJobObjectW that nothing else owns; OwnedHandle closes it once.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    set_limit_flags(&job, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE).then_some(job)
}

/// A handle with the rights to assign and terminate the process. Closed when the returned handle drops.
fn open_process(pid: u32) -> Option<OwnedHandle> {
    // SAFETY: a plain call with no pointers; a null result means failure.
    let raw = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is a fresh, non-null handle from OpenProcess that nothing else owns; OwnedHandle closes it once.
    Some(unsafe { OwnedHandle::from_raw_handle(raw) })
}

/// Sets the job's extended limit flags to `flags`. Returns whether the call succeeded.
fn set_limit_flags(job: &OwnedHandle, flags: u32) -> bool {
    // SAFETY: an all-zero JOBOBJECT_EXTENDED_LIMIT_INFORMATION is valid (plain integers and nulls).
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
    info.BasicLimitInformation.LimitFlags = flags;
    let Ok(len) = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()) else {
        return false;
    };
    // SAFETY: `info` outlives the call and is the struct the JobObjectExtendedLimitInformation class expects; `len`
    // is its size in bytes.
    unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&info).cast(),
            len,
        ) != 0
    }
}
