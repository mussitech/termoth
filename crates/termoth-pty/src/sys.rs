//! Minimal, tightly audited OS process-tree control, owner-only directory verification, and
//! interruptible PTY reader helpers.
//!
//! All `unsafe` interactions in `termoth-pty` are strictly confined to this module and
//! documented with explicit `// SAFETY:` invariants.

#[cfg(unix)]
use crate::jobs::Member;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use crate::jobs::{Holds, Stream};

/// Who started a process and when: all that is read to walk up a process tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessLineage {
    pub parent_pid: u32,
    /// Unix time in milliseconds.
    pub started_at_ms: u64,
}

/// A reader of the parent and start time of one process at a time, for one walk of the process
/// tree. It gives `None` when the OS will not tell (no such process, or an OS without support).
/// Never reads arguments or environment.
#[cfg(not(target_os = "linux"))]
pub fn process_lineage_reader() -> impl Fn(u32) -> Option<ProcessLineage> {
    process_lineage
}

#[cfg(target_os = "macos")]
fn process_lineage(pid: u32) -> Option<ProcessLineage> {
    // `proc_pidinfo` refuses another user's process, such as the `login` above a terminal's
    // shell; the kernel's process table does not.
    let Some(info) = bsd_info(pid) else {
        return table_lineage(pid);
    };
    Some(ProcessLineage {
        parent_pid: info.pbi_ppid,
        started_at_ms: started_at_us(&info) / 1_000,
    })
}

/// The parent and start time from the `kinfo_proc` of `KERN_PROC_PID`, which `libc` does not
/// declare for macOS. Only those two integers are read, at their 64-bit offsets.
#[cfg(target_os = "macos")]
fn table_lineage(pid: u32) -> Option<ProcessLineage> {
    /// `sizeof(struct kinfo_proc)`.
    const SIZE: usize = 648;
    /// `kp_proc.p_starttime`: `tv_sec`, then `tv_usec`.
    const STARTED_SEC: usize = 0;
    const STARTED_USEC: usize = 8;
    /// `kp_eproc.e_ppid`.
    const PARENT: usize = 560;

    let pid = libc::c_int::try_from(pid).ok().filter(|pid| *pid > 0)?;
    let mut name = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    let mut record = [0_u8; SIZE];
    let mut size = SIZE;
    // SAFETY: `name` holds the four integers counted, `record` is a writable buffer of `size`
    // bytes, and nothing is set.
    let failed = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            4,
            record.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0;
    // No such process gives an empty record.
    if failed || size != SIZE {
        return None;
    }
    let seconds = i64::from_ne_bytes(*record.get(STARTED_SEC..)?.first_chunk()?);
    let micros = i32::from_ne_bytes(*record.get(STARTED_USEC..)?.first_chunk()?);
    let parent = i32::from_ne_bytes(*record.get(PARENT..)?.first_chunk()?);
    Some(ProcessLineage {
        parent_pid: u32::try_from(parent).ok()?,
        started_at_ms: u64::try_from(seconds)
            .ok()?
            .saturating_mul(1_000)
            .saturating_add(u64::try_from(micros).ok()? / 1_000),
    })
}

/// One fixed-size record of `proc_pidinfo`, or `None` unless the kernel filled all of it.
///
/// # Safety
///
/// `T` must be the plain C struct of integers that `flavor` writes.
#[cfg(target_os = "macos")]
unsafe fn pid_info<T>(pid: u32, flavor: libc::c_int) -> Option<T> {
    let pid = libc::c_int::try_from(pid).ok().filter(|pid| *pid > 0)?;
    // SAFETY: the caller gives a plain C struct of integers, for which all zeroes is valid.
    let mut info: T = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(std::mem::size_of::<T>()).ok()?;
    // SAFETY: `info` is a valid output buffer of exactly `size` bytes.
    let read =
        unsafe { libc::proc_pidinfo(pid, flavor, 0, std::ptr::from_mut(&mut info).cast(), size) };
    (read == size).then_some(info)
}

#[cfg(target_os = "macos")]
fn bsd_info(pid: u32) -> Option<libc::proc_bsdinfo> {
    // SAFETY: `PROC_PIDTBSDINFO` writes a `proc_bsdinfo`.
    unsafe { pid_info(pid, libc::PROC_PIDTBSDINFO) }
}

#[cfg(target_os = "macos")]
fn started_at_us(info: &libc::proc_bsdinfo) -> u64 {
    info.pbi_start_tvsec
        .saturating_mul(1_000_000)
        .saturating_add(info.pbi_start_tvusec)
}

/// The folder a process is in now, `None` when the OS will not tell (or on an OS without
/// support). Never reads arguments or environment. It may stall on a network folder.
#[cfg(target_os = "macos")]
#[must_use]
pub fn process_cwd(pid: u32) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStringExt;

    // SAFETY: `PROC_PIDVNODEPATHINFO` writes a `proc_vnodepathinfo`.
    let info: libc::proc_vnodepathinfo = unsafe { pid_info(pid, libc::PROC_PIDVNODEPATHINFO) }?;
    let path: Vec<u8> = info
        .pvi_cdir
        .vip_path
        .as_flattened()
        .iter()
        .take_while(|&&byte| byte != 0)
        .map(|&byte| byte.to_ne_bytes()[0])
        .collect();
    (!path.is_empty()).then(|| std::ffi::OsString::from_vec(path).into())
}

#[cfg(target_os = "linux")]
#[must_use]
pub fn process_cwd(pid: u32) -> Option<std::path::PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[must_use]
pub fn process_cwd(_pid: u32) -> Option<std::path::PathBuf> {
    None
}

/// What a resource monitor reads of one process on macOS: never its arguments or environment.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessUsage {
    pub parent_pid: Option<u32>,
    /// Unix time in microseconds: tells a process from a later one with the same id.
    pub started_at_us: Option<u64>,
    /// User and system time used so far.
    pub cpu_time_ns: u64,
    pub rss_bytes: u64,
}

/// `None` when the OS will not tell (such as no such process). Of another user's it tells only the
/// parent: no start time, and CPU time and memory are `0`, as when only those are refused.
#[cfg(target_os = "macos")]
#[must_use]
pub fn process_usage(pid: u32) -> Option<ProcessUsage> {
    let Some(info) = bsd_info(pid) else {
        // SAFETY: `PROC_PIDT_SHORTBSDINFO` writes a `proc_bsdshortinfo`.
        let short: libc::proc_bsdshortinfo =
            unsafe { pid_info(pid, libc::PROC_PIDT_SHORTBSDINFO) }?;
        return Some(ProcessUsage {
            parent_pid: Some(short.pbsi_ppid).filter(|parent| *parent != 0),
            started_at_us: None,
            cpu_time_ns: 0,
            rss_bytes: 0,
        });
    };
    // SAFETY: `PROC_PIDTASKINFO` writes a `proc_taskinfo`.
    let task: Option<libc::proc_taskinfo> = unsafe { pid_info(pid, libc::PROC_PIDTASKINFO) };
    let (ticks, rss_bytes) = task.map_or((0, 0), |task| {
        (
            task.pti_total_user.saturating_add(task.pti_total_system),
            task.pti_resident_size,
        )
    });
    Some(ProcessUsage {
        parent_pid: Some(info.pbi_ppid).filter(|parent| *parent != 0),
        started_at_us: Some(started_at_us(&info)),
        cpu_time_ns: mach_ticks_to_ns(ticks),
        rss_bytes,
    })
}

/// Task times are in Mach absolute time units, which are not nanoseconds on Apple silicon.
#[cfg(target_os = "macos")]
fn mach_ticks_to_ns(ticks: u64) -> u64 {
    /// `mach_timebase_info_data_t`, declared here because `libc` deprecates its own.
    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }
    // SAFETY: the signature is that of `<mach/mach_time.h>`.
    unsafe extern "C" {
        fn mach_timebase_info(info: *mut Timebase) -> libc::c_int;
    }
    static TIMEBASE: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();

    let &(numer, denom) = TIMEBASE.get_or_init(|| {
        let mut base = Timebase { numer: 0, denom: 0 };
        // SAFETY: `base` is a valid output buffer for one `mach_timebase_info_data_t`.
        let status = unsafe { mach_timebase_info(&mut base) };
        if status == 0 && base.numer != 0 && base.denom != 0 {
            (base.numer, base.denom)
        } else {
            (1, 1)
        }
    });
    u64::try_from(u128::from(ticks) * u128::from(numer) / u128::from(denom)).unwrap_or(u64::MAX)
}

/// The ids of all processes. Empty when the OS will not list them.
#[cfg(target_os = "macos")]
#[must_use]
pub fn process_ids() -> Vec<u32> {
    // SAFETY: a null buffer of size 0 only asks how many processes there are.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let mut capacity = usize::try_from(count).unwrap_or(0).saturating_add(64);
    // A list that fills the buffer may have been cut short by processes started meanwhile.
    for _ in 0..8 {
        let mut pids: Vec<libc::pid_t> = vec![0; capacity];
        let Ok(size) = libc::c_int::try_from(std::mem::size_of_val(pids.as_slice())) else {
            break;
        };
        // SAFETY: `pids` is a writable buffer of exactly `size` bytes.
        let filled = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
        let Ok(filled) = usize::try_from(filled) else {
            break;
        };
        if filled < pids.len() {
            pids.truncate(filled);
            return pids
                .into_iter()
                .filter_map(|pid| u32::try_from(pid).ok())
                .collect();
        }
        capacity = capacity.saturating_mul(2);
    }
    Vec::new()
}

/// The path of the executable a process runs now, with symlinks already followed. It answers for
/// other users' processes too, but not once the file is gone from the disk.
#[cfg(target_os = "macos")]
#[must_use]
pub fn process_path(pid: u32) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStringExt as _;

    let pid = libc::c_int::try_from(pid).ok().filter(|pid| *pid > 0)?;
    let mut buffer = vec![0_u8; usize::try_from(libc::PROC_PIDPATHINFO_MAXSIZE).ok()?];
    let size = u32::try_from(buffer.len()).ok()?;
    // SAFETY: `buffer` is a writable buffer of exactly `size` bytes.
    let length = unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), size) };
    let length = usize::try_from(length).ok().filter(|length| *length > 0)?;
    buffer.truncate(length);
    Some(std::ffi::OsString::from_vec(buffer).into())
}

/// The name the kernel holds for a process, cut at 32 bytes.
#[cfg(target_os = "macos")]
#[must_use]
pub fn process_kernel_name(pid: u32) -> Option<String> {
    let info = bsd_info(pid)?;
    let name: Vec<u8> = info
        .pbi_name
        .iter()
        .map(|&byte| byte.cast_unsigned())
        .take_while(|&byte| byte != 0)
        .collect();
    (!name.is_empty()).then(|| String::from_utf8_lossy(&name).into_owned())
}

/// Every process with the process group it is in. One that ends meanwhile may be left out.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[must_use]
pub fn process_groups() -> Vec<(u32, u32)> {
    #[cfg(target_os = "macos")]
    let pids = process_ids();
    #[cfg(target_os = "linux")]
    let pids: Vec<u32> = std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    pids.into_iter()
        .filter_map(|pid| {
            let id = libc::pid_t::try_from(pid).ok()?;
            // SAFETY: `getpgid` takes a plain value and fails with -1.
            let group = unsafe { libc::getpgid(id) };
            Some((pid, u32::try_from(group).ok()?))
        })
        .collect()
}

/// The file name of the program a process runs, or the kernel's name for it once that file is
/// gone from the disk. Never its arguments or environment.
#[cfg(target_os = "macos")]
#[must_use]
pub fn process_name(pid: u32) -> Option<String> {
    executable_name(pid).or_else(|| process_kernel_name(pid))
}

/// [`name_of_executable`] of the file a process runs now.
#[cfg(target_os = "macos")]
#[must_use]
pub fn executable_name(pid: u32) -> Option<String> {
    name_of_executable(&process_path(pid)?)
}

/// The executable's file name. The path has symlinks followed, and the name a process was
/// started by is only found among its arguments, so a link reads as its target.
// shortcut: a link to a file with another name is known only for `claude` (here) and for GNU
// screen, socat and netcat (`shows_another_place`); add a rule when another turns up.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[must_use]
pub fn name_of_executable(path: &std::path::Path) -> Option<String> {
    let mut parts = path.iter().rev();
    let file = parts.next()?;
    if parts.next().is_some_and(|dir| dir == "versions")
        && parts.next().is_some_and(|dir| dir == "claude")
    {
        return Some("claude".to_owned());
    }
    Some(file.to_string_lossy().into_owned())
}

/// [`name_of_executable`] of the file a process runs, or the kernel's name for it, cut at 15
/// bytes, as `linux_process_name` chooses. Never its arguments or environment.
#[cfg(target_os = "linux")]
#[must_use]
pub fn process_name(pid: u32) -> Option<String> {
    termoth_protocol::linux_process_name(program_of(pid), comm_of(pid))
}

/// What a person is told runs in `pid`: its `comm`, which holds a script's own name, unless that
/// is only what Node 24 calls its main thread. Never its arguments or environment.
#[cfg(target_os = "linux")]
#[must_use]
pub fn process_label(pid: u32) -> Option<String> {
    process_label_for(pid, comm_of(pid))
}

/// [`process_label`] for a `comm` already read. The program is looked up only when it is needed.
#[cfg(target_os = "linux")]
#[must_use]
pub fn process_label_for(pid: u32, comm: Option<String>) -> Option<String> {
    label_of(comm, || program_of(pid))
}

#[cfg(target_os = "linux")]
fn label_of(comm: Option<String>, program: impl FnOnce() -> Option<String>) -> Option<String> {
    match comm {
        Some(comm) if comm == "MainThread" => {
            match termoth_protocol::linux_process_name(program(), Some(comm.clone())) {
                // A shell would read as one that only waits.
                Some(name) if !termoth_protocol::is_shell_or_wrapper(&name) => Some(name),
                _ => Some(comm),
            }
        }
        Some(comm) if !comm.is_empty() => Some(comm),
        _ => termoth_protocol::linux_process_name(program(), None),
    }
}

/// The file name of the program `pid` runs.
#[cfg(target_os = "linux")]
fn program_of(pid: u32) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|path| name_of_executable(&path))
        // The link says so once the file was replaced, as by an upgrade.
        .map(|name| {
            name.strip_suffix(" (deleted)")
                .map_or(name.clone(), str::to_owned)
        })
}

#[cfg(target_os = "linux")]
fn comm_of(pid: u32) -> Option<String> {
    // The kernel may cut a name in the middle of a character.
    std::fs::read(format!("/proc/{pid}/comm")).ok().map(|name| {
        String::from_utf8_lossy(&name)
            .trim_end_matches('\n')
            .to_owned()
    })
}

/// A reader of the parent and start time of one process at a time, from `/proc/<pid>/stat`, for
/// one walk of the process tree. The boot time is worked out once, here, so that a clock step
/// cannot reorder the start times of one walk. Never reads arguments or environment.
#[cfg(target_os = "linux")]
pub fn process_lineage_reader() -> impl Fn(u32) -> Option<ProcessLineage> {
    let boot = boot_time_ms();
    move |pid| process_lineage(pid, boot?)
}

/// When the machine booted, in Unix milliseconds. The `btime` of `/proc/stat` is in whole seconds,
/// which would put a process before what was said up to a second earlier.
#[cfg(target_os = "linux")]
fn boot_time_ms() -> Option<u64> {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    // SAFETY: `timespec` is a plain C struct of integers, for which all zeroes is valid.
    let mut since: libc::timespec = unsafe { std::mem::zeroed() };
    // SAFETY: `since` is a valid output buffer for one `timespec`.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut since) } != 0 {
        return None;
    }
    let since = Duration::new(
        u64::try_from(since.tv_sec).ok()?,
        u32::try_from(since.tv_nsec).ok()?,
    );
    let boot = SystemTime::now().checked_sub(since)?;
    u64::try_from(boot.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}

#[cfg(target_os = "linux")]
fn process_lineage(pid: u32, boot_ms: u64) -> Option<ProcessLineage> {
    let (parent_pid, ticks) = parent_and_start_ticks(pid)?;
    // SAFETY: `sysconf` takes a plain value and has no preconditions.
    let per_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })
        .ok()
        .filter(|hz| *hz > 0)?;
    Some(ProcessLineage {
        parent_pid,
        started_at_ms: boot_ms.saturating_add(ticks.saturating_mul(1_000) / per_second),
    })
}

/// When a process started, in the kernel's clock ticks since boot. Unlike a Unix time worked out
/// from it, this does not move when the clock is set.
#[cfg(target_os = "linux")]
#[must_use]
pub fn process_start_ticks(pid: u32) -> Option<u64> {
    parent_and_start_ticks(pid).map(|(_, ticks)| ticks)
}

#[cfg(target_os = "linux")]
fn parent_and_start_ticks(pid: u32) -> Option<(u32, u64)> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let stat = String::from_utf8_lossy(&stat);
    // The process name sits in parentheses and may itself hold spaces and parentheses.
    let mut fields = stat.get(stat.rfind(')')? + 1..)?.split_ascii_whitespace();
    // Fields 4 (parent) and 22 (start, in clock ticks since boot) of proc(5).
    let parent_pid = fields.nth(1)?.parse().ok()?;
    let ticks: u64 = fields.nth(17)?.parse().ok()?;
    Some((parent_pid, ticks))
}

/// No way to ask about a single process here.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn process_lineage(_pid: u32) -> Option<ProcessLineage> {
    None
}

/// Windows keeps the parent id after the parent exits, so callers must compare start times.
/// `None` when the process cannot be opened.
#[cfg(windows)]
fn process_lineage(pid: u32) -> Option<ProcessLineage> {
    use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_BASIC_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    /// 100 ns intervals between 1601-01-01 and 1970-01-01.
    const UNIX_EPOCH_FILETIME: u64 = 116_444_736_000_000_000;

    if pid == 0 {
        return None;
    }
    let basic_size = u32::try_from(std::mem::size_of::<PROCESS_BASIC_INFORMATION>()).ok()?;
    // SAFETY: `OpenProcess` takes plain values and returns null on failure.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut basic = PROCESS_BASIC_INFORMATION::default();
    // SAFETY: `handle` is open with query access and `basic` is a valid buffer of the size given.
    let status = unsafe {
        NtQueryInformationProcess(
            handle,
            ProcessBasicInformation,
            std::ptr::from_mut(&mut basic).cast(),
            basic_size,
            std::ptr::null_mut(),
        )
    };
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: `handle` has query access and all four outputs are valid `FILETIME`s.
    let timed =
        unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) };
    // SAFETY: `handle` is owned here and closed exactly once.
    unsafe { CloseHandle(handle) };
    if status < 0 || timed == 0 {
        return None;
    }
    let created = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    Some(ProcessLineage {
        parent_pid: u32::try_from(basic.InheritedFromUniqueProcessId).ok()?,
        started_at_ms: created.checked_sub(UNIX_EPOCH_FILETIME)? / 10_000,
    })
}

/// Whether a process with this id exists, without reading anything about it.
///
/// A process of another user counts as existing, and so does one the OS refuses to tell about:
/// only a definite "no such process" (or an exited process on Windows) returns `false`.
#[cfg(unix)]
#[must_use]
pub fn process_exists(pid: u32) -> bool {
    let Some(pid) = libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 0) else {
        return false;
    };
    // SAFETY: signal 0 delivers nothing and `pid > 0` names a single process, never a group.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Whether a process with this id exists, without reading anything about it.
///
/// A process of another user counts as existing, and so does one the OS refuses to tell about:
/// only a definite "no such process" or an exited process returns `false`.
#[cfg(windows)]
#[must_use]
pub fn process_exists(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return false;
    }
    // SAFETY: `OpenProcess` takes plain values and returns null on failure.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        // SAFETY: `GetLastError` has no preconditions and follows the failed call directly.
        return unsafe { GetLastError() } != ERROR_INVALID_PARAMETER;
    }
    let mut code = 0_u32;
    // SAFETY: `handle` was just opened with query access and `code` is a valid output pointer.
    let read = unsafe { GetExitCodeProcess(handle, &mut code) };
    // SAFETY: `handle` is owned here and closed exactly once.
    let _ = unsafe { CloseHandle(handle) };
    // An exited process stays openable while anyone holds a handle to it. `STILL_ACTIVE` is also
    // an exit code a process may end with.
    read == 0 || (i32::try_from(code).is_ok_and(|code| code == STILL_ACTIVE) && !is_signaled(pid))
}

/// Whether the process object of `pid` says it has ended. `false` where that may not be asked.
#[cfg(windows)]
fn is_signaled(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    // SAFETY: `OpenProcess` takes plain values and returns null on failure.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return false;
    }
    // SAFETY: `handle` was just opened with wait access, and a wait of zero only asks.
    let ended = unsafe { WaitForSingleObject(handle, 0) } == WAIT_OBJECT_0;
    // SAFETY: `handle` is owned here and closed exactly once.
    let _ = unsafe { CloseHandle(handle) };
    ended
}

#[cfg(unix)]
pub(crate) fn effective_uid() -> u32 {
    // SAFETY: `geteuid(2)` takes no arguments, has no preconditions, and is always safe to call.
    unsafe { libc::geteuid() }
}

#[cfg(unix)]
pub(crate) fn verify_owner_only_dir(
    path: &std::path::Path,
    expected_uid: u32,
) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::io;
    use std::mem::MaybeUninit;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let bytes = path.as_os_str().as_bytes();
    if bytes.ends_with(b"/") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "shell integration directory path must not end with trailing slash",
        ));
    }
    let c_path = CString::new(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "shell integration directory path contains NUL byte",
        )
    })?;
    if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing symlinked shell integration directory",
        ));
    }

    // SAFETY: `c_path` is a valid NUL-terminated C string; `open(2)` with `O_RDONLY` requires no
    // mode argument and returns either a newly opened fd >= 0 or `-1` with errno set.
    let raw_fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw_fd >= 0` is a newly opened, exclusively owned file descriptor.
    let dir_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `dir_fd` is an open file descriptor owned by this function and `stat` is a valid
    // writable pointer for `fstat(2)`.
    if unsafe { libc::fstat(dir_fd.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstat(2)` returned `0`, fully initializing `stat`.
    let stat = unsafe { stat.assume_init() };

    if (stat.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "shell integration directory path is not a directory",
        ));
    }
    if stat.st_uid != expected_uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "shell integration directory is not owned by current user",
        ));
    }
    if (stat.st_mode & 0o7777) != 0o700 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "shell integration directory does not have owner-only 0700 permissions",
        ));
    }
    Ok(())
}

/// The live processes of the sessions `leaders` lead, in one pass over the process table.
#[cfg(target_os = "macos")]
pub(crate) fn session_members(leaders: &[libc::pid_t]) -> Vec<Member> {
    process_ids()
        .into_iter()
        .filter_map(|id| {
            let pid = libc::pid_t::try_from(id).ok().filter(|pid| *pid > 0)?;
            // SAFETY: `getsid` takes a plain id and fails for one that names no process.
            let session = unsafe { libc::getsid(pid) };
            if !leaders.contains(&session) {
                return None;
            }
            // The short record is the one the OS also gives of another user's process.
            let info = short_info(id).filter(|info| info.pbsi_status != libc::SZOMB)?;
            let group = libc::pid_t::try_from(info.pbsi_pgid).ok()?;
            Some(Member {
                pid: id,
                group,
                session,
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
pub(crate) fn session_members(leaders: &[libc::pid_t]) -> Vec<Member> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let pid: u32 = entry.ok()?.file_name().to_str()?.parse().ok()?;
            let stat = Stat::read(pid)?;
            (leaders.contains(&stat.session) && !stat.ended).then_some(Member {
                pid,
                group: stat.group,
                session: stat.session,
            })
        })
        .collect()
}

/// No way to list a session here.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
pub(crate) fn session_members(_leaders: &[libc::pid_t]) -> Vec<Member> {
    Vec::new()
}

/// What is read of `/proc/<pid>/stat`.
#[cfg(target_os = "linux")]
struct Stat {
    ended: bool,
    group: libc::pid_t,
    session: libc::pid_t,
    terminal: u32,
    foreground_group: libc::pid_t,
}

#[cfg(target_os = "linux")]
impl Stat {
    fn read(pid: u32) -> Option<Self> {
        // The name may be cut in the middle of a character.
        let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
        let stat = String::from_utf8_lossy(&stat);
        // Fields 3 (state) and 5 to 8 of proc(5), after the name.
        let mut fields = stat.get(stat.rfind(')')? + 1..)?.split_ascii_whitespace();
        let state = fields.next()?;
        Some(Self {
            ended: matches!(state, "Z" | "X"),
            group: fields.nth(1)?.parse().ok()?,
            session: fields.next()?.parse().ok()?,
            terminal: fields.next()?.parse::<i32>().ok()?.cast_unsigned(),
            foreground_group: fields.next()?.parse().ok()?,
        })
    }
}

#[cfg(target_os = "macos")]
fn short_info(pid: u32) -> Option<libc::proc_bsdshortinfo> {
    // SAFETY: `PROC_PIDT_SHORTBSDINFO` writes a `proc_bsdshortinfo`.
    unsafe { pid_info(pid, libc::PROC_PIDT_SHORTBSDINFO) }
}

/// The kernel's name for a process, which may be another user's. Never reads arguments.
#[cfg(target_os = "macos")]
pub(crate) fn member_name(pid: u32) -> Option<String> {
    process_kernel_name(pid).or_else(|| {
        let name: Vec<u8> = short_info(pid)?
            .pbsi_comm
            .iter()
            .map(|&byte| byte.cast_unsigned())
            .take_while(|&byte| byte != 0)
            .collect();
        (!name.is_empty()).then(|| String::from_utf8_lossy(&name).into_owned())
    })
}

/// [`process_label`], which may be another user's.
#[cfg(target_os = "linux")]
pub(crate) fn member_name(pid: u32) -> Option<String> {
    process_label(pid)
}

/// Whether what is typed at its terminal may reach `pid`: its input is that terminal, or the OS
/// will not tell.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[must_use]
pub fn may_read_terminal(pid: u32) -> bool {
    // Of the ids, only the process's own matters for its input.
    let member = Member {
        pid,
        group: 0,
        session: 0,
    };
    member_holds(&member)
        .is_none_or(|holds| matches!(holds.input, Stream::Terminal | Stream::Hidden))
}

/// `struct proc_fileinfo` of `<sys/proc_info.h>`, which `libc` does not have.
#[cfg(target_os = "macos")]
#[repr(C)]
struct ProcFileInfo {
    _open_flags: u32,
    _status: u32,
    _offset: i64,
    _kind: i32,
    _guard_flags: u32,
}

/// `struct vnode_fdinfo` of `<sys/proc_info.h>`.
#[cfg(target_os = "macos")]
#[repr(C)]
struct VnodeFdInfo {
    _file: ProcFileInfo,
    vnode: libc::vnode_info,
}

/// `struct pipe_fdinfo` of `<sys/proc_info.h>`.
#[cfg(target_os = "macos")]
#[repr(C)]
struct PipeFdInfo {
    _file: ProcFileInfo,
    _stat: libc::vinfo_stat,
    handle: u64,
    peer_handle: u64,
    _status: i32,
    _reserved: i32,
}

/// The pipe behind descriptor `fd` of a process, or `None` if it is none.
#[cfg(target_os = "macos")]
fn pipe_info(pid: libc::c_int, fd: libc::c_int) -> Option<PipeFdInfo> {
    const PROC_PIDFDPIPEINFO: libc::c_int = 6;
    let size = libc::c_int::try_from(std::mem::size_of::<PipeFdInfo>()).ok()?;
    // SAFETY: a plain C struct of integers, for which all zeroes is valid.
    let mut info: PipeFdInfo = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a valid output buffer of exactly `size` bytes.
    let read = unsafe {
        libc::proc_pidfdinfo(
            pid,
            fd,
            PROC_PIDFDPIPEINFO,
            std::ptr::from_mut(&mut info).cast(),
            size,
        )
    };
    (read == size).then_some(info)
}

/// The pipes `pid` holds an end of, each by its own handle; a writer names the other end's, so
/// one that matches writes what `pid` reads. Empty when the OS will not tell.
#[cfg(target_os = "macos")]
pub(crate) fn read_pipes(pid: u32) -> std::collections::HashSet<u64> {
    let mut pipes = std::collections::HashSet::new();
    let Ok(pid) = libc::c_int::try_from(pid) else {
        return pipes;
    };
    let entry = std::mem::size_of::<libc::proc_fdinfo>();
    // SAFETY: a null buffer of size 0 only asks how much room the list needs.
    let needed =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    let capacity = usize::try_from(needed).unwrap_or(0) / entry + 16;
    let empty = libc::proc_fdinfo {
        proc_fd: 0,
        proc_fdtype: 0,
    };
    let mut fds = vec![empty; capacity];
    let Ok(size) = libc::c_int::try_from(capacity * entry) else {
        return pipes;
    };
    // SAFETY: `fds` is a writable buffer of exactly `size` bytes.
    let filled =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), size) };
    fds.truncate(usize::try_from(filled).unwrap_or(0) / entry);
    let kind = libc::PROX_FDTYPE_PIPE.cast_unsigned();
    for fd in fds.iter().filter(|fd| fd.proc_fdtype == kind) {
        if let Some(pipe) = pipe_info(pid, fd.proc_fd) {
            pipes.insert(pipe.handle);
        }
    }
    pipes
}

/// Whether the character device `device` is the process's `terminal`: that device itself, or
/// `/dev/tty`, which stands for the terminal of whoever opens it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn is_terminal(device: u64, terminal: u32) -> bool {
    use std::os::unix::fs::MetadataExt;

    device == u64::from(terminal)
        || std::fs::metadata("/dev/tty").is_ok_and(|tty| tty.rdev() == device)
}

/// What descriptor `fd` of a process is, `terminal` being the device of its terminal.
#[cfg(target_os = "macos")]
fn stream(pid: u32, fd: libc::c_int, terminal: u32) -> Stream {
    const PROC_PIDFDVNODEINFO: libc::c_int = 1;
    let (Ok(pid), Ok(size)) = (
        libc::c_int::try_from(pid),
        libc::c_int::try_from(std::mem::size_of::<VnodeFdInfo>()),
    ) else {
        return Stream::Other;
    };
    // SAFETY: a plain C struct of integers, for which all zeroes is valid.
    let mut info: VnodeFdInfo = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a valid output buffer of exactly `size` bytes.
    let read = unsafe {
        libc::proc_pidfdinfo(
            pid,
            fd,
            PROC_PIDFDVNODEINFO,
            std::ptr::from_mut(&mut info).cast(),
            size,
        )
    };
    // A pipe or a socket is no vnode, and gives nothing.
    if read != size {
        return pipe_info(pid, fd).map_or(Stream::Other, |pipe| Stream::Pipe(pipe.peer_handle));
    }
    let stat = info.vnode.vi_stat;
    match stat.vst_mode & libc::S_IFMT {
        libc::S_IFCHR if is_terminal(u64::from(stat.vst_rdev), terminal) => Stream::Terminal,
        libc::S_IFREG => Stream::File,
        _ => Stream::Other,
    }
}

/// The inode of the anonymous pipe behind a `/proc/<pid>/fd` link, the same at both ends.
#[cfg(target_os = "linux")]
fn pipe_inode(link: &std::path::Path) -> Option<u64> {
    let target = std::fs::read_link(link).ok()?;
    let inode = target.to_str()?.strip_prefix("pipe:[")?.strip_suffix(']')?;
    inode.parse().ok()
}

/// The pipes `pid` holds the reading end of. Empty when the OS will not tell.
#[cfg(target_os = "linux")]
pub(crate) fn read_pipes(pid: u32) -> std::collections::HashSet<u64> {
    use std::os::unix::fs::MetadataExt;

    let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return std::collections::HashSet::new();
    };
    entries
        .filter_map(|entry| {
            let link = entry.ok()?.path();
            // The mode of the link itself tells how the descriptor was opened.
            let writes = std::fs::symlink_metadata(&link).ok()?.mode() & 0o200 != 0;
            (!writes).then(|| pipe_inode(&link)).flatten()
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn stream(pid: u32, fd: u32, terminal: u32) -> Stream {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let link = std::path::PathBuf::from(format!("/proc/{pid}/fd/{fd}"));
    match std::fs::metadata(&link) {
        Ok(found) if found.file_type().is_char_device() && is_terminal(found.rdev(), terminal) => {
            Stream::Terminal
        }
        Ok(found) if found.is_file() => Stream::File,
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => Stream::Hidden,
        _ => pipe_inode(&link).map_or(Stream::Other, Stream::Pipe),
    }
}

/// Whose a process is, whether it is in front at its terminal, and what its input and output are.
#[cfg(target_os = "macos")]
pub(crate) fn member_holds(member: &Member) -> Option<Holds> {
    // SAFETY: `geteuid` takes no arguments and never fails.
    let me = unsafe { libc::geteuid() };
    if short_info(member.pid)?.pbsi_uid != me {
        return Some(Holds {
            foreign: true,
            foreground: false,
            input: Stream::Hidden,
            output: Stream::Hidden,
        });
    }
    let info = bsd_info(member.pid)?;
    Some(Holds {
        foreign: false,
        foreground: libc::pid_t::try_from(info.e_tpgid).ok() == Some(member.group),
        input: stream(member.pid, libc::STDIN_FILENO, info.e_tdev),
        output: stream(member.pid, libc::STDOUT_FILENO, info.e_tdev),
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn member_holds(member: &Member) -> Option<Holds> {
    // SAFETY: `geteuid` takes no arguments and never fails.
    let me = unsafe { libc::geteuid() };
    let stat = Stat::read(member.pid)?;
    // The effective user, second of the line: the owner of the files in `/proc` is not it for a
    // process that forbids tracing.
    let status = std::fs::read(format!("/proc/{}/status", member.pid)).ok()?;
    let user: libc::uid_t = String::from_utf8_lossy(&status)
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))?
        .split_ascii_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    Some(Holds {
        foreign: user != me,
        foreground: stat.foreground_group == member.group,
        input: stream(member.pid, 0, stat.terminal),
        output: stream(member.pid, 1, stat.terminal),
    })
}

/// The process groups of the session the child `leader` leads. A process that left the session
/// (`setsid`, a `tmux` server) is not in it.
///
/// A session keeps its id from being reused only while it has members. So once the leader is
/// reaped, a process with that id is a later one, and nothing of its session is ours.
#[cfg(unix)]
pub(crate) fn session_groups(leader: u32, leader_reaped: bool) -> Vec<libc::pid_t> {
    let Some(leader) = libc::pid_t::try_from(leader).ok().filter(|pid| *pid > 1) else {
        return Vec::new();
    };
    // SAFETY: `getsid(0)` asks about the caller and has no preconditions.
    if leader == unsafe { libc::getsid(0) } {
        return Vec::new();
    }
    let members = session_members(&[leader]);
    if leader_reaped
        && members
            .iter()
            .any(|member| libc::pid_t::try_from(member.pid) == Ok(leader))
    {
        return Vec::new();
    }
    let mut groups: Vec<libc::pid_t> = members.into_iter().map(|member| member.group).collect();
    groups.sort_unstable();
    groups.dedup();
    groups
}

/// Sends `signal` to each process group, never to the caller's. A stopped one is woken to take a
/// polite signal.
#[cfg(unix)]
pub(crate) fn signal_groups(groups: &[libc::pid_t], signal: libc::c_int) {
    // SAFETY: `getpgrp` takes no arguments, has no pointer preconditions, and is always safe to call.
    let caller_pgrp = unsafe { libc::getpgrp() };
    for &pgid in groups {
        if pgid > 1 && pgid != caller_pgrp {
            // SAFETY: `pgid > 1` guarantees `-pgid` is strictly negative and never `-1` (all
            // processes) or `0` (caller's process group); `libc::kill` accepts plain integer IDs.
            let _ = unsafe { libc::kill(-pgid, signal) };
            if signal == libc::SIGTERM {
                // SAFETY: as above.
                let _ = unsafe { libc::kill(-pgid, libc::SIGCONT) };
            }
        }
    }
}

#[cfg(unix)]
pub(crate) fn send_sigterm(
    fg_pgid: Option<libc::pid_t>,
    child_pid: Option<u32>,
    whole_session: bool,
) {
    send_unix_signal(fg_pgid, child_pid, whole_session, libc::SIGTERM);
}

#[cfg(unix)]
pub(crate) fn send_sigkill(
    fg_pgid: Option<libc::pid_t>,
    child_pid: Option<u32>,
    whole_session: bool,
) {
    send_unix_signal(fg_pgid, child_pid, whole_session, libc::SIGKILL);
}

/// Signals the unreaped child and its foreground group, and with `whole_session` every other group
/// of its session.
#[cfg(unix)]
fn send_unix_signal(
    fg_pgid: Option<libc::pid_t>,
    child_pid: Option<u32>,
    whole_session: bool,
    signal: libc::c_int,
) {
    // SAFETY: `getpgrp` takes no arguments, has no pointer preconditions, and is always safe to call.
    let caller_pgrp = unsafe { libc::getpgrp() };
    let child = child_pid
        .and_then(|p| libc::pid_t::try_from(p).ok())
        .filter(|&pid| pid > 1 && pid != caller_pgrp);

    let mut groups = child_pid
        .filter(|_| whole_session)
        .map_or_else(Vec::new, |pid| session_groups(pid, false));
    // The child was spawned with `setsid()`, so its id is also its group's.
    groups.extend(fg_pgid.into_iter().chain(child));
    groups.sort_unstable();
    groups.dedup();
    signal_groups(&groups, signal);

    if let Some(pid) = child {
        // SAFETY: `pid > 1` is a positive process identifier; `libc::kill` takes plain integers.
        let _ = unsafe { libc::kill(pid, signal) };
    }
}

#[cfg(unix)]
pub(crate) mod unix_reader {
    use std::fmt;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Owned wakeup pipe write-end paired with [`UnixPtyReader`] so teardown interrupts a
    /// blocked `poll()` immediately even when an orphaned grandchild still holds the slave PTY.
    pub(crate) struct UnixReaderWakeup {
        write_end: OwnedFd,
    }

    impl fmt::Debug for UnixReaderWakeup {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("UnixReaderWakeup")
                .field("fd", &self.write_end.as_raw_fd())
                .finish()
        }
    }

    impl UnixReaderWakeup {
        /// Writes a single non-blocking byte to wake the reader thread's `poll()` call.
        pub(crate) fn wake(&self) {
            let byte: [u8; 1] = [1];
            // SAFETY: `self.write_end` is an owned non-blocking pipe fd valid for the lifetime of
            // `self`, and `byte` is a 1-byte readable buffer.
            let _ = unsafe { libc::write(self.write_end.as_raw_fd(), byte.as_ptr().cast(), 1) };
        }
    }

    /// Interruptible POSIX PTY master reader backed by `poll(2)` + a self-pipe wakeup channel.
    ///
    /// Never changes the flags of the PTY master's open file description, which the master and the
    /// writer share. On Linux the writer makes it non-blocking, so reading tolerates `EAGAIN`.
    pub(crate) struct UnixPtyReader {
        pty_fd: OwnedFd,
        wake_read: OwnedFd,
    }

    impl fmt::Debug for UnixPtyReader {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("UnixPtyReader")
                .field("pty_fd", &self.pty_fd.as_raw_fd())
                .finish()
        }
    }

    impl UnixPtyReader {
        /// Duplicates `master_fd` with `FD_CLOEXEC` and constructs a non-blocking `FD_CLOEXEC`
        /// wakeup pipe pair.
        pub(crate) fn from_master_fd(master_fd: RawFd) -> io::Result<(Self, UnixReaderWakeup)> {
            let pty_fd = dup_cloexec(master_fd)?;
            let (wake_read, wake_write) = create_wakeup_pipe()?;
            Ok((
                Self { pty_fd, wake_read },
                UnixReaderWakeup {
                    write_end: wake_write,
                },
            ))
        }

        /// Waits for PTY output or a teardown stop signal.
        ///
        /// Returns:
        /// - `Ok(None)` when `stop` was requested (or the wakeup pipe closed).
        /// - `Ok(Some(0))` on natural PTY EOF (or Linux `EIO` when all slave fds close).
        /// - `Ok(Some(n))` with `n > 0` bytes written into `buf`.
        pub(crate) fn read_interruptible(
            &mut self,
            buf: &mut [u8],
            stop: &AtomicBool,
        ) -> io::Result<Option<usize>> {
            if buf.is_empty() {
                return Ok(Some(0));
            }

            loop {
                if stop.load(Ordering::Acquire) {
                    return Ok(None);
                }

                let mut fds = [
                    libc::pollfd {
                        fd: self.pty_fd.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: self.wake_read.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];

                // SAFETY: `fds` is a valid, initialized 2-element `pollfd` array whose fds remain
                // open and owned by `self` across the `poll(2)` call.
                let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                if rc < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }

                if stop.load(Ordering::Acquire) {
                    return Ok(None);
                }

                let wake_revents = fds[1].revents;
                if (wake_revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                    return Ok(None);
                }
                if (wake_revents & libc::POLLIN) != 0 {
                    let mut drain = [0u8; 32];
                    // SAFETY: `self.wake_read` is an owned non-blocking fd and `drain` is a valid
                    // writable stack buffer.
                    let _ = unsafe {
                        libc::read(
                            self.wake_read.as_raw_fd(),
                            drain.as_mut_ptr().cast(),
                            drain.len(),
                        )
                    };
                    if stop.load(Ordering::Acquire) {
                        return Ok(None);
                    }
                }

                let pty_revents = fds[0].revents;
                if (pty_revents & libc::POLLNVAL) != 0 {
                    return Ok(Some(0));
                }
                if (pty_revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                    // SAFETY: `self.pty_fd` is an owned open fd and `buf` is valid writable memory
                    // for `buf.len()` bytes.
                    let n = unsafe {
                        libc::read(self.pty_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len())
                    };
                    if n < 0 {
                        let err = io::Error::last_os_error();
                        // `WouldBlock`: nothing to read after all, so wait in `poll` again.
                        if matches!(
                            err.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) {
                            continue;
                        }
                        if err.raw_os_error() == Some(libc::EIO) {
                            // Linux reports EIO on PTY master read once all slave descriptors close.
                            return Ok(Some(0));
                        }
                        return Err(err);
                    }
                    return Ok(Some(usize::try_from(n).unwrap_or(0)));
                }
            }
        }
    }

    pub(super) fn dup_cloexec(master_fd: RawFd) -> io::Result<OwnedFd> {
        if master_fd < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid PTY master file descriptor",
            ));
        }
        // SAFETY: `master_fd >= 0` is a live open descriptor borrowed from `MasterPty`;
        // `F_DUPFD_CLOEXEC` atomically duplicates it with `FD_CLOEXEC` set or returns `-1`.
        let dup_fd = unsafe { libc::fcntl(master_fd, libc::F_DUPFD_CLOEXEC, 0) };
        if dup_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `dup_fd >= 0` is a newly created, exclusively owned descriptor from `fcntl`.
        Ok(unsafe { OwnedFd::from_raw_fd(dup_fd) })
    }

    fn create_wakeup_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
        let mut fds = [-1 as libc::c_int; 2];
        // SAFETY: `fds` is a valid writable 2-element `c_int` array as required by `pipe(2)`.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // Wrap immediately in `OwnedFd` so any subsequent `fcntl` failure closes both descriptors.
        // SAFETY: `pipe(2)` succeeded and returned two newly allocated, exclusively owned fds.
        let read_end = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        // SAFETY: `pipe(2)` succeeded and returned two newly allocated, exclusively owned fds.
        let write_end = unsafe { OwnedFd::from_raw_fd(fds[1]) };

        set_cloexec_and_nonblock(&read_end)?;
        set_cloexec_and_nonblock(&write_end)?;
        Ok((read_end, write_end))
    }

    pub(super) fn set_cloexec_and_nonblock(fd: &OwnedFd) -> io::Result<()> {
        let raw = fd.as_raw_fd();
        // SAFETY: `raw` is a valid open descriptor owned by `fd`.
        let fd_flags = unsafe { libc::fcntl(raw, libc::F_GETFD) };
        if fd_flags < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a valid open descriptor owned by `fd`.
        if unsafe { libc::fcntl(raw, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }

        // SAFETY: `raw` is a valid open descriptor owned by `fd`.
        let fl_flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
        if fl_flags < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a valid open descriptor owned by `fd`.
        if unsafe { libc::fcntl(raw, libc::F_SETFL, fl_flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// PTY input writer that a close can always stop.
///
/// A blocking write to a Linux PTY master whose input buffer is full does not return when the
/// child is killed, or even once every slave descriptor is closed. So the master is made
/// non-blocking and the wait for room happens in `poll(2)`, where it can be given up.
#[cfg(target_os = "linux")]
pub(crate) mod linux_writer {
    use super::unix_reader::{dup_cloexec, set_cloexec_and_nonblock};
    use std::fs::File;
    use std::io::{self, Write};
    use std::mem::MaybeUninit;
    use std::os::fd::{AsRawFd, RawFd};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    /// How long a wait for room may go without noticing [`WriterGate::stop`].
    const STOP_CHECK_MS: u8 = 50;

    /// Waits for room in the PTY input buffer until told to stop.
    pub(crate) struct WriterGate {
        /// Owned, so that `poll` can never watch a closed and reused descriptor number.
        master: File,
        stopped: AtomicBool,
    }

    impl WriterGate {
        pub(crate) fn stop(&self) {
            self.stopped.store(true, Ordering::Release);
        }

        /// `true` once the PTY takes input again, `false` after [`Self::stop`] or a hangup.
        pub(crate) fn wait_for_room(&self) -> io::Result<bool> {
            while !self.stopped.load(Ordering::Acquire) {
                let mut fds = libc::pollfd {
                    fd: self.master.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                };
                // SAFETY: `fds` is one initialized `pollfd`, matching the count of 1, and its
                // descriptor is owned by `self` for the whole call.
                let rc = unsafe { libc::poll(&mut fds, 1, STOP_CHECK_MS.into()) };
                if rc < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() != io::ErrorKind::Interrupted {
                        return Err(err);
                    }
                } else if (fds.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                    return Ok(false);
                } else if (fds.revents & libc::POLLOUT) != 0 {
                    return Ok(true);
                }
            }
            Ok(false)
        }

        /// The terminal's end-of-file character, unless it is disabled or cannot be read.
        fn eof_char(&self) -> Option<u8> {
            let mut termios = MaybeUninit::<libc::termios>::zeroed();
            // SAFETY: the descriptor is owned by `self` and `termios` is a valid writable pointer.
            if unsafe { libc::tcgetattr(self.master.as_raw_fd(), termios.as_mut_ptr()) } != 0 {
                return None;
            }
            // SAFETY: `termios` is plain integers, zeroed above and filled by `tcgetattr(3)`.
            let eof = unsafe { termios.assume_init() }.c_cc[libc::VEOF];
            (eof != 0).then_some(eof)
        }
    }

    /// Used instead of `portable_pty`'s writer, whose drop always sends a newline and EOF: after
    /// a cut write, those would make a surviving shell run the part of the line it got.
    pub(crate) struct LinuxPtyWriter {
        gate: Arc<WriterGate>,
        /// A write failed, so the input may end in the middle of a line.
        cut: bool,
    }

    impl LinuxPtyWriter {
        /// Writes to the master `master_fd`, making it non-blocking. The slave is a separate
        /// open file description, so the child's side stays blocking.
        pub(crate) fn new(master_fd: RawFd) -> io::Result<(Self, Arc<WriterGate>)> {
            let fd = dup_cloexec(master_fd)?;
            set_cloexec_and_nonblock(&fd)?;
            let gate = Arc::new(WriterGate {
                master: File::from(fd),
                stopped: AtomicBool::new(false),
            });
            let writer = Self {
                gate: Arc::clone(&gate),
                cut: false,
            };
            Ok((writer, gate))
        }

        fn write_when_room(&self, buf: &[u8]) -> io::Result<usize> {
            let mut refused_after_room = false;
            loop {
                match (&self.gate.master).write(buf) {
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                    result => return result,
                }
                // Should `poll` report room that the write then refuses, do not spin on it.
                if refused_after_room {
                    thread::sleep(Duration::from_millis(STOP_CHECK_MS.into()));
                }
                if !self.gate.wait_for_room()? {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "PTY closed with input still unwritten",
                    ));
                }
                refused_after_room = true;
            }
        }
    }

    impl Write for LinuxPtyWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let result = self.write_when_room(buf);
            // `write_all` retries an interrupted write, so that one cuts nothing.
            if let Err(err) = &result
                && err.kind() != io::ErrorKind::Interrupted
            {
                self.cut = true;
            }
            result
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Drop for LinuxPtyWriter {
        /// Ends the input as `portable_pty`'s writer does, unless a write was cut.
        fn drop(&mut self) {
            if !self.cut
                && let Some(eof) = self.gate.eof_char()
            {
                // Refused when the input buffer is full; there is nothing to do about it here.
                let _ = (&self.gate.master).write_all(&[b'\n', eof]);
            }
        }
    }
}

#[cfg(windows)]
pub(crate) mod win {
    use std::fmt;
    use std::io;
    use std::os::windows::io::{AsRawHandle, BorrowedHandle, OwnedHandle, RawHandle};
    use std::ptr;
    use windows_sys::Win32::Foundation::{
        CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};

    fn is_valid_handle(handle: HANDLE) -> bool {
        !handle.is_null() && handle != INVALID_HANDLE_VALUE
    }

    /// Own handle of a process, to wait for its end without holding its `portable_pty::Child`.
    #[derive(Debug)]
    pub(crate) struct ProcessExit(OwnedHandle);

    impl ProcessExit {
        /// Duplicates the handle of `child`.
        pub(crate) fn of(child: &dyn portable_pty::Child) -> io::Result<Self> {
            let handle = child
                .as_raw_handle()
                .filter(|handle| is_valid_handle(*handle))
                .ok_or_else(|| io::Error::other("child has no process handle"))?;
            // SAFETY: `handle` is valid and owned by `child`, which is borrowed past this use.
            let handle = unsafe { BorrowedHandle::borrow_raw(handle) };
            handle.try_clone_to_owned().map(Self)
        }

        /// Blocks until the process ends. Fails if that cannot be told.
        pub(crate) fn wait(&self) -> io::Result<()> {
            // SAFETY: the handle is owned by `self`, so it stays open during the wait.
            let waited = unsafe { WaitForSingleObject(self.0.as_raw_handle(), INFINITE) };
            if waited == WAIT_OBJECT_0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }

        /// Whether the process has ended, whatever its exit code is.
        pub(crate) fn has_ended(&self) -> bool {
            // SAFETY: the handle is owned by `self`, and a wait of zero only asks.
            unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) == WAIT_OBJECT_0 }
        }
    }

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
                .field("assigned", &is_valid_handle(self.handle))
                .finish()
        }
    }

    impl WindowsJobObject {
        /// Creates an anonymous Job Object with `KILL_ON_JOB_CLOSE` and assigns `process_handle`.
        ///
        /// Returns `None` if job creation or assignment is disallowed by the host environment,
        /// allowing callers to gracefully fall back to direct process termination.
        pub(crate) fn create_and_assign(process_handle: RawHandle) -> Option<Self> {
            if !is_valid_handle(process_handle) {
                return None;
            }

            // SAFETY: Both pointers are null (default security descriptor, unnamed job object),
            // which is explicitly documented as valid for `CreateJobObjectW`.
            let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if !is_valid_handle(job) {
                let err = io::Error::last_os_error();
                tracing::debug!(
                    error = %err,
                    "CreateJobObjectW failed; falling back to direct child kill"
                );
                return None;
            }

            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            let Ok(info_len) =
                u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
            else {
                // SAFETY: `job` is a valid handle returned by `CreateJobObjectW`.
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
                let err = io::Error::last_os_error();
                tracing::debug!(
                    error = %err,
                    "SetInformationJobObject(KILL_ON_JOB_CLOSE) failed; falling back to direct child kill"
                );
                // SAFETY: `job` is a valid handle we exclusively own.
                let _ = unsafe { CloseHandle(job) };
                return None;
            }

            // SAFETY: `job` is a valid job object handle and `process_handle` is a live process
            // handle borrowed from the spawned `portable_pty::Child`.
            let assigned = unsafe { AssignProcessToJobObject(job, process_handle) };
            if assigned == 0 {
                let err = io::Error::last_os_error();
                tracing::debug!(
                    error = %err,
                    "AssignProcessToJobObject failed; falling back to direct child kill"
                );
                // SAFETY: `job` is a valid handle we exclusively own.
                let _ = unsafe { CloseHandle(job) };
                return None;
            }

            Some(Self { handle: job })
        }

        /// Forcefully terminates all processes assigned to this Job Object.
        pub(crate) fn terminate(&self, exit_code: u32) {
            if is_valid_handle(self.handle) {
                // SAFETY: `self.handle` is a valid Job Object handle owned for the lifetime of `self`.
                let _ = unsafe { TerminateJobObject(self.handle, exit_code) };
            }
        }
    }

    impl Drop for WindowsJobObject {
        fn drop(&mut self) {
            if is_valid_handle(self.handle) {
                // SAFETY: `self.handle` is exclusively owned by `self` and closed exactly once here.
                let _ = unsafe { CloseHandle(self.handle) };
                self.handle = ptr::null_mut();
            }
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod lineage_tests {
    use super::*;

    /// The offsets read by hand agree with the kernel, and `launchd`, root's, is told about.
    #[test]
    fn the_process_table_agrees_with_proc_pidinfo() {
        let own = std::process::id();
        assert_eq!(table_lineage(own), process_lineage(own));
        assert!(bsd_info(own).is_some());
        assert_eq!(process_lineage(1).map(|init| init.parent_pid), Some(0));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod label_tests {
    use super::label_of;

    /// What closing asks about: a script must not read as a shell that only waits.
    #[test]
    fn a_script_keeps_its_name() {
        for (program, comm, label) in [
            ("bash", "script.sh", "script.sh"),
            ("node", "MainThread", "node"),
            ("node", "npm", "npm"),
            ("bash", "bash", "bash"),
            ("bash", "MainThread", "MainThread"),
        ] {
            let told = label_of(Some(comm.to_owned()), || Some(program.to_owned()));
            assert_eq!(told.as_deref(), Some(label), "{program} {comm}");
        }
    }
}
