//! Minimal, tightly audited OS process-tree control helpers.
//!
//! All `unsafe` interactions in `termoth-pty` are strictly confined to this module and
//! documented with explicit `// SAFETY:` invariants.

#[cfg(unix)]
pub(crate) fn send_sigterm(fg_pgid: Option<libc::pid_t>, child_pid: Option<u32>) {
    send_unix_signal(fg_pgid, child_pid, libc::SIGTERM);
}

#[cfg(unix)]
pub(crate) fn send_sigkill(fg_pgid: Option<libc::pid_t>, child_pid: Option<u32>) {
    send_unix_signal(fg_pgid, child_pid, libc::SIGKILL);
}

#[cfg(unix)]
fn send_unix_signal(fg_pgid: Option<libc::pid_t>, child_pid: Option<u32>, signal: libc::c_int) {
    // SAFETY: `getpgrp` takes no arguments, has no pointer preconditions, and is always safe to call.
    let caller_pgrp = unsafe { libc::getpgrp() };

    let mut signaled_group: Option<libc::pid_t> = None;

    if let Some(pgid) = fg_pgid
        && pgid > 1
        && pgid != caller_pgrp
    {
        // SAFETY: `pgid > 1` guarantees `-pgid` is strictly negative and never `-1` (all
        // processes) or `0` (caller's process group); `libc::kill` accepts plain integer IDs.
        let _ = unsafe { libc::kill(-pgid, signal) };
        signaled_group = Some(pgid);
    }

    if let Some(pid) = child_pid.and_then(|p| libc::pid_t::try_from(p).ok())
        && pid > 1
        && pid != caller_pgrp
    {
        if signaled_group != Some(pid) {
            // SAFETY: Child was spawned with `setsid()`, making `pid` its own process-group
            // leader; `pid > 1 && pid != caller_pgrp` guarantees `-pid` targets only that group.
            let _ = unsafe { libc::kill(-pid, signal) };
        }
        // SAFETY: `pid > 1` is a positive process identifier; `libc::kill` takes plain integers.
        let _ = unsafe { libc::kill(pid, signal) };
    }
}

#[cfg(windows)]
pub(crate) mod win {
    use std::fmt;
    use std::os::windows::io::RawHandle;
    use std::ptr;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };

    /// Owned Windows Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so
    /// child process trees are deterministically terminated on close or unexpected exit.
    pub(crate) struct WindowsJobObject {
        handle: HANDLE,
    }

    // SAFETY: A Windows kernel job object `HANDLE` is thread-agnostic; ownership is guarded by
    // a `Mutex<Option<WindowsJobObject>>` so `CloseHandle` is called at most once on drop.
    unsafe impl Send for WindowsJobObject {}

    impl fmt::Debug for WindowsJobObject {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("WindowsJobObject")
                .field("assigned", &(!self.handle.is_null()))
                .finish()
        }
    }

    impl WindowsJobObject {
        /// Creates an anonymous Job Object with `KILL_ON_JOB_CLOSE` and assigns `process_handle`.
        ///
        /// Returns `None` if job creation or assignment is disallowed by the host environment,
        /// allowing callers to gracefully fall back to direct process termination.
        pub(crate) fn create_and_assign(process_handle: RawHandle) -> Option<Self> {
            if process_handle.is_null() {
                return None;
            }

            // SAFETY: Both pointers are null (default security descriptor, unnamed job object),
            // which is explicitly documented as valid for `CreateJobObjectW`.
            let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if job.is_null() {
                tracing::debug!("CreateJobObjectW failed; falling back to direct child kill");
                return None;
            }

            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            let Ok(info_len) =
                u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
            else {
                // SAFETY: `job` is a valid non-null handle returned by `CreateJobObjectW`.
                let _ = unsafe { CloseHandle(job) };
                return None;
            };

            // SAFETY: `job` is a valid handle we exclusively own, `info` is an initialized
            // `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` struct matching `JobObjectExtendedLimitInformation`,
            // and `info_len` equals its exact byte size.
            let set_ok = unsafe {
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    ptr::from_ref(&info).cast(),
                    info_len,
                )
            };
            if set_ok == 0 {
                tracing::debug!(
                    "SetInformationJobObject(KILL_ON_JOB_CLOSE) failed; falling back to direct child kill"
                );
                // SAFETY: `job` is a valid non-null handle we exclusively own.
                let _ = unsafe { CloseHandle(job) };
                return None;
            }

            // SAFETY: `job` is a valid job object handle and `process_handle` is a live process
            // handle borrowed from the spawned `portable_pty::Child`.
            let assigned = unsafe { AssignProcessToJobObject(job, process_handle) };
            if assigned == 0 {
                tracing::debug!(
                    "AssignProcessToJobObject failed; falling back to direct child kill"
                );
                // SAFETY: `job` is a valid non-null handle we exclusively own.
                let _ = unsafe { CloseHandle(job) };
                return None;
            }

            Some(Self { handle: job })
        }

        /// Forcefully terminates all processes assigned to this Job Object.
        pub(crate) fn terminate(&self, exit_code: u32) {
            if !self.handle.is_null() {
                // SAFETY: `self.handle` is a valid Job Object handle owned for the lifetime of `self`.
                let _ = unsafe { TerminateJobObject(self.handle, exit_code) };
            }
        }
    }

    impl Drop for WindowsJobObject {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: `self.handle` is exclusively owned by `self` and closed exactly once here.
                let _ = unsafe { CloseHandle(self.handle) };
                self.handle = ptr::null_mut();
            }
        }
    }
}
