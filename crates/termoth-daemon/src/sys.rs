//! Minimal, tightly audited OS IPC security primitives for `termoth-daemon`.
//!
//! All `unsafe` interactions in `termoth-daemon` are strictly confined to this module and
//! documented with explicit `// SAFETY:` invariants:
//! - Unix: `geteuid(2)` for verifying owner-only socket directories, socket files, and peer UIDs.
//! - Windows: current process token SID lookup, SDDL-to-`SecurityDescriptor` conversion for
//!   owner-only Named Pipe DACLs (`D:P(A;;GA;;;<user-sid>)`), and client-side pipe owner/DACL
//!   verification via `GetSecurityInfo`, and the named mutex that marks whose a pipe is.
//! - [`volumes`]: the mount table (`getfsstat(2)` on macOS, drive types on Windows), which says
//!   which volumes are on this machine without touching any of them.

use std::path::PathBuf;

#[cfg(unix)]
pub(crate) fn effective_uid() -> u32 {
    // SAFETY: `geteuid(2)` takes no arguments, has no pointer preconditions, and never fails.
    unsafe { libc::geteuid() }
}

/// Portable Unix `O_NOFOLLOW | O_NONBLOCK` flag bitmask for symlink-safe, non-blocking file opens.
#[cfg(unix)]
pub(crate) const UNIX_OPEN_NOFOLLOW_NONBLOCK: i32 = libc::O_NOFOLLOW | libc::O_NONBLOCK;

/// Portable Unix `ELOOP` errno returned by `open(2)` with `O_NOFOLLOW` on a symlink.
#[cfg(unix)]
pub(crate) const UNIX_ELOOP: i32 = libc::ELOOP;

/// A mounted volume: where it is, and whether it is on a disk of this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    /// The folder or drive it is mounted at.
    pub point: PathBuf,
    /// `false` for a network or automounted volume, and for one of an unknown kind.
    pub local: bool,
}

/// What is mounted, from the kernel's table: no volume is asked anything. `None` when the table
/// cannot be read whole.
#[cfg(target_os = "macos")]
#[must_use]
pub fn volumes() -> Option<Vec<Volume>> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;

    // SAFETY: with a null buffer of size zero, `getfsstat(2)` only counts the mounts.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    // Room for mounts made since. A table that fills it may be cut short.
    let room = usize::try_from(count).ok().filter(|count| *count > 0)? + 8;
    let mut table: Vec<libc::statfs> = std::iter::repeat_with(|| {
        // SAFETY: `statfs` is a C struct of integers and arrays of them, valid when all zero.
        unsafe { std::mem::zeroed() }
    })
    .take(room)
    .collect();
    let bytes = libc::c_int::try_from(std::mem::size_of_val(table.as_slice())).ok()?;
    // SAFETY: `table` is writable for `bytes` bytes, which is its size.
    let filled = unsafe { libc::getfsstat(table.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
    let filled = usize::try_from(filled)
        .ok()
        .filter(|filled| (1..room).contains(filled))?;
    let local = u32::try_from(libc::MNT_LOCAL).ok()?;
    let automounted = u32::try_from(libc::MNT_AUTOMOUNTED).ok()?;
    let volume = |mount: &libc::statfs| {
        let point: Vec<u8> = mount
            .f_mntonname
            .iter()
            .map(|byte| u8::from_ne_bytes(byte.to_ne_bytes()))
            .take_while(|byte| *byte != 0)
            .collect();
        Volume {
            point: PathBuf::from(OsStr::from_bytes(&point)),
            local: mount.f_flags & local != 0 && mount.f_flags & automounted == 0,
        }
    };
    Some(table.iter().take(filled).map(volume).collect())
}

/// What is mounted, from the kernel's table: no volume is asked anything. `None` when the table
/// cannot be read whole.
#[cfg(target_os = "linux")]
#[must_use]
pub fn volumes() -> Option<Vec<Volume>> {
    // Kinds that keep their files on this machine. Any other may be on a network.
    const LOCAL: &[&str] = &[
        "ext2", "ext3", "ext4", "btrfs", "xfs", "f2fs", "zfs", "bcachefs", "jfs", "reiserfs",
        "nilfs2", "vfat", "msdos", "exfat", "ntfs", "ntfs3", "fuseblk", "hfs", "hfsplus",
        "iso9660", "udf", "squashfs", "erofs", "overlay", "ecryptfs", "tmpfs", "ramfs", "devtmpfs",
    ];
    let volume = |line: &str| -> Option<Volume> {
        let (mount, filesystem) = line.split_once(" - ")?;
        // The table writes a blank, a tab, a new line and a backslash as octal.
        let point = mount
            .split(' ')
            .nth(4)?
            .replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\");
        Some(Volume {
            point: PathBuf::from(point),
            local: LOCAL.contains(&filesystem.split(' ').next()?),
        })
    };
    let table = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    let volumes: Vec<Volume> = table.lines().map(volume).collect::<Option<_>>()?;
    (!volumes.is_empty()).then_some(volumes)
}

/// The drives and their kinds, which Windows knows without asking them. `None` when it names none.
#[cfg(windows)]
#[must_use]
pub fn volumes() -> Option<Vec<Volume>> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    use windows_sys::Win32::System::WindowsProgramming::{
        DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE,
    };

    // SAFETY: `GetLogicalDrives` takes no arguments and returns one bit for each drive letter.
    let drives = unsafe { GetLogicalDrives() };
    let volume = |(bit, letter): (usize, char)| {
        if drives & (1 << bit) == 0 {
            return None;
        }
        let root = format!("{letter}:\\");
        let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
        Some(Volume {
            point: PathBuf::from(root),
            local: matches!(
                kind,
                DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_CDROM | DRIVE_RAMDISK
            ),
        })
    };
    let volumes: Vec<Volume> = ('A'..='Z').enumerate().filter_map(volume).collect();
    (!volumes.is_empty()).then_some(volumes)
}

/// No table is read on other systems.
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
#[must_use]
pub fn volumes() -> Option<Vec<Volume>> {
    None
}

#[cfg(windows)]
pub(crate) mod win {
    use std::ffi::c_void;
    use std::io;
    use std::mem::{offset_of, size_of};
    use std::os::windows::io::{
        AsHandle as _, AsRawHandle, BorrowedHandle, FromRawHandle as _, OwnedHandle,
    };
    use std::ptr;

    use interprocess::os::windows::security_descriptor::{
        AsSecurityDescriptorExt as _, BorrowedSecurityDescriptor, SecurityDescriptor,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER,
        ERROR_PIPE_BUSY, ERROR_SUCCESS, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, GetTokenInformation,
        IsValidSecurityDescriptor, IsValidSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        PSID, SECURITY_ATTRIBUTES, TOKEN_INFORMATION_CLASS, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER,
        TokenOwner, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::READ_CONTROL;
    use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;
    use windows_sys::Win32::System::Threading::{
        CreateMutexW, GetCurrentProcess, OpenMutexW, OpenProcessToken,
    };
    use windows_sys::core::PWSTR;

    const MAX_SID_UTF16_LEN: usize = 1024;
    const MIN_SID_BYTES: usize = 8;

    fn is_valid_handle(handle: HANDLE) -> bool {
        !handle.is_null() && handle != INVALID_HANDLE_VALUE
    }

    struct OwnedWinHandle(HANDLE);

    impl Drop for OwnedWinHandle {
        fn drop(&mut self) {
            if is_valid_handle(self.0) {
                // SAFETY: `self.0` is an owned Win32 kernel handle opened by `OpenProcessToken`
                // and closed exactly once here on drop.
                let _ = unsafe { CloseHandle(self.0) };
                self.0 = ptr::null_mut();
            }
        }
    }

    struct LocalFreeGuard(*mut c_void);

    impl Drop for LocalFreeGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated on the Win32 local heap by
                // `ConvertSidToStringSidW`, `ConvertStringSecurityDescriptorToSecurityDescriptorW`,
                // or `GetSecurityInfo`, and is freed exactly once here on drop.
                let _ = unsafe { LocalFree(self.0) };
                self.0 = ptr::null_mut();
            }
        }
    }

    fn open_current_process_token() -> io::Result<OwnedWinHandle> {
        let mut token: HANDLE = ptr::null_mut();
        // SAFETY: `GetCurrentProcess()` returns the current process pseudo-handle (which requires
        // no closing), and `&mut token` is a valid writable output pointer for `OpenProcessToken`.
        let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if !is_valid_handle(token) {
            return Err(io::Error::other(
                "OpenProcessToken succeeded but returned an invalid handle",
            ));
        }
        Ok(OwnedWinHandle(token))
    }

    fn query_token_info(
        token: HANDLE,
        class: TOKEN_INFORMATION_CLASS,
        min_struct_size: usize,
    ) -> io::Result<Vec<u8>> {
        let mut required_len: u32 = 0;
        // SAFETY: Passing a null buffer with length 0 queries the required byte size into
        // `required_len` per the `GetTokenInformation` Win32 contract.
        let first_ok =
            unsafe { GetTokenInformation(token, class, ptr::null_mut(), 0, &mut required_len) };
        if first_ok == 0 {
            let err = io::Error::last_os_error();
            let is_insufficient = err.raw_os_error().and_then(|code| u32::try_from(code).ok())
                == Some(ERROR_INSUFFICIENT_BUFFER);
            if !is_insufficient {
                return Err(err);
            }
        }

        let buf_len = usize::try_from(required_len)
            .map_err(|_| io::Error::other("token information buffer size overflow"))?;
        if buf_len == 0 || buf_len < min_struct_size {
            return Err(io::Error::other(
                "GetTokenInformation returned insufficient buffer size",
            ));
        }

        let mut buf = vec![0u8; buf_len];
        let mut written_len: u32 = 0;
        // SAFETY: `token` is a live handle with `TOKEN_QUERY` access, `buf` is a valid writable
        // buffer of `required_len` bytes, and `&mut written_len` is a valid output pointer.
        let ok = unsafe {
            GetTokenInformation(
                token,
                class,
                buf.as_mut_ptr().cast(),
                required_len,
                &mut written_len,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let written = usize::try_from(written_len)
            .map_err(|_| io::Error::other("token information written size overflow"))?;
        if written < min_struct_size || written > buf.len() {
            return Err(io::Error::other(
                "GetTokenInformation returned invalid written length",
            ));
        }
        buf.truncate(written);
        Ok(buf)
    }

    fn extract_token_user_sid(buf: &[u8]) -> io::Result<PSID> {
        if buf.len() < size_of::<TOKEN_USER>() {
            return Err(io::Error::other("TokenUser buffer smaller than TOKEN_USER"));
        }
        // SAFETY: `buf` contains at least `size_of::<TOKEN_USER>()` bytes initialized by
        // `GetTokenInformation(TokenUser)`. `read_unaligned` avoids alignment assumptions on `Vec<u8>`.
        let token_user = unsafe { ptr::read_unaligned(buf.as_ptr().cast::<TOKEN_USER>()) };
        let sid = token_user.User.Sid;
        // SAFETY: `sid` points into `buf` (which stays alive for the caller's scope) and
        // `IsValidSid` validates the SID header before any further use.
        if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
            return Err(io::Error::other("current process TokenUser SID is invalid"));
        }
        Ok(sid)
    }

    fn extract_token_owner_sid(buf: &[u8]) -> io::Result<PSID> {
        if buf.len() < size_of::<TOKEN_OWNER>() {
            return Err(io::Error::other(
                "TokenOwner buffer smaller than TOKEN_OWNER",
            ));
        }
        // SAFETY: `buf` contains at least `size_of::<TOKEN_OWNER>()` bytes initialized by
        // `GetTokenInformation(TokenOwner)`.
        let token_owner = unsafe { ptr::read_unaligned(buf.as_ptr().cast::<TOKEN_OWNER>()) };
        let sid = token_owner.Owner;
        // SAFETY: `sid` points into `buf` and `IsValidSid` validates the SID structure.
        if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
            return Err(io::Error::other(
                "current process TokenOwner SID is invalid",
            ));
        }
        Ok(sid)
    }

    /// Returns the canonical SDDL string form (`S-1-5-...`) of the current process token user SID.
    ///
    /// Derived strictly from the kernel process token (`GetTokenInformation(TokenUser)`) rather
    /// than spoofable environment variables (`USERNAME` / `USERDOMAIN`).
    pub(crate) fn current_user_sid_string() -> io::Result<String> {
        let token = open_current_process_token()?;
        let user_buf = query_token_info(token.0, TokenUser, size_of::<TOKEN_USER>())?;
        let user_sid = extract_token_user_sid(&user_buf)?;

        let mut wide_ptr: PWSTR = ptr::null_mut();
        // SAFETY: `user_sid` is a validated SID pointing into `user_buf`, and `&mut wide_ptr` is a
        // valid output pointer receiving a `LocalAlloc`-allocated NUL-terminated UTF-16 string.
        let ok = unsafe { ConvertSidToStringSidW(user_sid, &mut wide_ptr) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if wide_ptr.is_null() {
            return Err(io::Error::other(
                "ConvertSidToStringSidW returned a null pointer",
            ));
        }
        let _guard = LocalFreeGuard(wide_ptr.cast());

        let mut units = Vec::new();
        let mut found_nul = false;
        for offset in 0..MAX_SID_UTF16_LEN {
            // SAFETY: `wide_ptr` is a valid NUL-terminated UTF-16 string allocated by
            // `ConvertSidToStringSidW`; iteration stops immediately at the terminating NUL or cap.
            let unit = unsafe { *wide_ptr.add(offset) };
            if unit == 0 {
                found_nul = true;
                break;
            }
            units.push(unit);
        }
        if !found_nul {
            return Err(io::Error::other(
                "ConvertSidToStringSidW output exceeded maximum length without NUL terminator",
            ));
        }

        let sid_str = String::from_utf16(&units)
            .map_err(|_| io::Error::other("ConvertSidToStringSidW produced invalid UTF-16"))?;
        if !sid_str.starts_with("S-")
            || !sid_str
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(io::Error::other(
                "unexpected characters in current user SID string",
            ));
        }
        Ok(sid_str)
    }

    /// Builds an owned Windows [`SecurityDescriptor`] with a protected owner-only DACL
    /// (`D:P(A;;GA;;;<current-user-sid>)`) denying all other local and remote principals.
    pub(crate) fn current_user_owner_only_sd() -> io::Result<SecurityDescriptor> {
        let user_sid = current_user_sid_string()?;
        let sddl = format!("D:P(A;;GA;;;{user_sid})");
        let wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();

        let mut raw_sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let mut sd_size: u32 = 0;
        // SAFETY: `wide` is a NUL-terminated UTF-16 SDDL string, `SDDL_REVISION_1` is the standard
        // revision, and `raw_sd`/`sd_size` are valid writable out-pointers.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut raw_sd,
                &mut sd_size,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if raw_sd.is_null() {
            return Err(io::Error::other(
                "ConvertStringSecurityDescriptorToSecurityDescriptorW returned null",
            ));
        }
        let _guard = LocalFreeGuard(raw_sd);

        // SAFETY: `raw_sd` is non-null and owned by `_guard`; `IsValidSecurityDescriptor` validates
        // the descriptor structure before converting it to an owned `SecurityDescriptor`.
        if unsafe { IsValidSecurityDescriptor(raw_sd) } == 0 {
            return Err(io::Error::other(
                "constructed Windows security descriptor failed validation",
            ));
        }

        // SAFETY: `raw_sd` is a valid, non-null self-relative security descriptor that remains
        // alive until `_guard` drops after `to_owned_sd()` deep-clones it into absolute format.
        let borrowed = unsafe { BorrowedSecurityDescriptor::from_ptr(raw_sd.cast_const()) };
        borrowed.to_owned_sd()
    }

    /// The mutex that goes with the pipe `name`. `Global`, because pipe names are machine-wide.
    fn marker_name(name: &str) -> Vec<u16> {
        format!(r"Global\{name}")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect()
    }

    /// Creates, or opens, the owner-only named mutex that marks the pipe `name` as this user's.
    /// It is never locked: it exists for as long as the handle.
    pub(crate) fn create_owner_marker(name: &str) -> io::Result<OwnedHandle> {
        let descriptor = current_user_owner_only_sd()?;
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>())
                .map_err(|_| io::Error::other("SECURITY_ATTRIBUTES size overflow"))?,
            lpSecurityDescriptor: ptr::null_mut(),
            bInheritHandle: 0,
        };
        descriptor.write_to_security_attributes(&mut attributes);
        let wide = marker_name(name);
        // SAFETY: `attributes` points at `descriptor`, and `wide` is NUL-terminated; both outlive
        // the call.
        let handle = unsafe { CreateMutexW(&attributes, 0, wide.as_ptr()) };
        if !is_valid_handle(handle) {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `CreateMutexW` returned a new handle that nothing else owns.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    /// Whether the marker of the pipe `name` exists and passes the pipe's owner and DACL check.
    /// Another user can create the name first, but not with this user as its owner.
    pub(crate) fn owner_marker_is_ours(name: &str) -> bool {
        let wide = marker_name(name);
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let handle = unsafe { OpenMutexW(READ_CONTROL, 0, wide.as_ptr()) };
        if !is_valid_handle(handle) {
            return false;
        }
        // SAFETY: `OpenMutexW` returned a new handle that nothing else owns.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        verify_pipe_owner_and_dacl(handle.as_handle()).is_ok()
    }

    /// Returns `true` when `CreateNamedPipeW` with `FILE_FLAG_FIRST_PIPE_INSTANCE` failed because
    /// an instance of the pipe already exists.
    pub(crate) fn is_pipe_already_running_error(err: &io::Error) -> bool {
        err.raw_os_error()
            .and_then(|code| u32::try_from(code).ok())
            .is_some_and(|code| {
                matches!(
                    code,
                    ERROR_ACCESS_DENIED | ERROR_ALREADY_EXISTS | ERROR_PIPE_BUSY
                )
            })
    }

    /// Verifies that a connected Windows named pipe handle (or the marker's) is owned by the current user (or the
    /// current process's default `TokenOwner`, e.g., elevated Administrators) and has a non-null
    /// DACL whose ACEs are exclusively `ACCESS_ALLOWED_ACE_TYPE` entries authorizing the current
    /// process token user SID.
    pub(crate) fn verify_pipe_owner_and_dacl(handle: BorrowedHandle<'_>) -> io::Result<()> {
        let token = open_current_process_token()?;
        let user_buf = query_token_info(token.0, TokenUser, size_of::<TOKEN_USER>())?;
        let owner_buf = query_token_info(token.0, TokenOwner, size_of::<TOKEN_OWNER>())?;
        let my_user_sid = extract_token_user_sid(&user_buf)?;
        let my_owner_sid = extract_token_owner_sid(&owner_buf)?;

        let mut pipe_owner_sid: PSID = ptr::null_mut();
        let mut pipe_dacl: *mut ACL = ptr::null_mut();
        let mut raw_sd: PSECURITY_DESCRIPTOR = ptr::null_mut();

        // SAFETY: `handle` is an open pipe or mutex handle with `READ_CONTROL` (included in
        // `GENERIC_READ`); out-pointers for owner, DACL, and security descriptor are valid, and
        // `raw_sd` is immediately wrapped in `LocalFreeGuard` on `ERROR_SUCCESS`.
        let status = unsafe {
            GetSecurityInfo(
                handle.as_raw_handle(),
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut pipe_owner_sid,
                ptr::null_mut(),
                &mut pipe_dacl,
                ptr::null_mut(),
                &mut raw_sd,
            )
        };
        if status != ERROR_SUCCESS {
            let code = i32::try_from(status).unwrap_or(5);
            return Err(io::Error::from_raw_os_error(code));
        }
        let _sd_guard = LocalFreeGuard(raw_sd);

        // SAFETY: `pipe_owner_sid` points into `raw_sd` (guarded by `_sd_guard`) and is validated
        // before calling `EqualSid`.
        if pipe_owner_sid.is_null() || unsafe { IsValidSid(pipe_owner_sid) } == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "named pipe security descriptor has no valid owner SID",
            ));
        }

        // SAFETY: `pipe_owner_sid`, `my_user_sid`, and `my_owner_sid` are all validated SIDs
        // whose backing allocations remain alive for this call.
        let owner_matches = unsafe {
            EqualSid(pipe_owner_sid, my_user_sid) != 0
                || EqualSid(pipe_owner_sid, my_owner_sid) != 0
        };
        if !owner_matches {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "named pipe server is not owned by the current user",
            ));
        }

        if pipe_dacl.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "named pipe has a NULL DACL permitting unrestricted access",
            ));
        }

        let mut acl_size = ACL_SIZE_INFORMATION::default();
        let acl_size_len = u32::try_from(size_of::<ACL_SIZE_INFORMATION>())
            .map_err(|_| io::Error::other("ACL_SIZE_INFORMATION size overflow"))?;
        // SAFETY: `pipe_dacl` is a non-null ACL inside `raw_sd` (alive via `_sd_guard`), and
        // `acl_size` matches `AclSizeInformation` with exact byte length `acl_size_len`.
        let info_ok = unsafe {
            GetAclInformation(
                pipe_dacl.cast_const(),
                ptr::from_mut(&mut acl_size).cast(),
                acl_size_len,
                AclSizeInformation,
            )
        };
        if info_ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if acl_size.AceCount == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "named pipe DACL contains no access entries",
            ));
        }

        let sid_offset = offset_of!(ACCESS_ALLOWED_ACE, SidStart);
        let mut saw_current_user_allow = false;
        for idx in 0..acl_size.AceCount {
            let mut ace_ptr: *mut c_void = ptr::null_mut();
            // SAFETY: `idx < acl_size.AceCount` and `pipe_dacl` is a valid ACL inside `_sd_guard`.
            if unsafe { GetAce(pipe_dacl.cast_const(), idx, &mut ace_ptr) } == 0
                || ace_ptr.is_null()
            {
                return Err(io::Error::last_os_error());
            }

            // SAFETY: Every ACE returned by `GetAce` starts with an initialized `ACE_HEADER`.
            let header = unsafe { ptr::read_unaligned(ace_ptr.cast::<ACE_HEADER>()) };
            if u32::from(header.AceType) != ACCESS_ALLOWED_ACE_TYPE {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "named pipe DACL contains unexpected non-allow ACE type",
                ));
            }
            let ace_size = usize::from(header.AceSize);
            if ace_size < sid_offset + MIN_SID_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "named pipe DACL contains malformed ACCESS_ALLOWED_ACE",
                ));
            }
            // SAFETY: `ace_size >= sid_offset + MIN_SID_BYTES` (8 B), so advancing by `sid_offset`
            // points to at least the 8-byte embedded SID header inside `_sd_guard`.
            let ace_sid_bytes = unsafe { ace_ptr.cast::<u8>().add(sid_offset) };
            // SAFETY: `ace_sid_bytes` points to at least `MIN_SID_BYTES` (8) initialized bytes
            // inside `_sd_guard`; byte offset 1 is `SID.SubAuthorityCount`.
            let sub_auth_count = unsafe { *ace_sid_bytes.add(1) };
            let required_ace_size = sid_offset + MIN_SID_BYTES + 4 * usize::from(sub_auth_count);
            if ace_size < required_ace_size {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "named pipe DACL contains truncated SID in ACCESS_ALLOWED_ACE",
                ));
            }
            let ace_sid: PSID = ace_sid_bytes.cast();
            // SAFETY: `ace_size >= sid_offset + 8 + 4 * sub_auth_count`, so the entire embedded
            // SID (8-byte header plus all sub-authorities) lies within the ACE buffer inside
            // `_sd_guard`; `IsValidSid` validates it before comparing against `my_user_sid`.
            if unsafe { IsValidSid(ace_sid) } == 0 || unsafe { EqualSid(ace_sid, my_user_sid) } == 0
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "named pipe DACL allows a principal other than the current user",
                ));
            }
            saw_current_user_allow = true;
        }

        if !saw_current_user_allow {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "named pipe DACL does not grant access to the current user",
            ));
        }

        Ok(())
    }
}

/// The process at the other end of a Unix socket, which `peer_creds` does not give on macOS.
#[cfg(target_os = "macos")]
pub(crate) fn peer_pid(socket: std::os::fd::BorrowedFd<'_>) -> Option<u32> {
    use std::os::fd::AsRawFd as _;

    let mut pid: libc::pid_t = 0;
    let mut len = libc::socklen_t::try_from(std::mem::size_of::<libc::pid_t>()).ok()?;
    // SAFETY: `pid` is a valid output buffer of `len` bytes, and the descriptor is borrowed open.
    let failed = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            std::ptr::from_mut(&mut pid).cast(),
            &mut len,
        )
    } != 0;
    u32::try_from(pid).ok().filter(|pid| !failed && *pid > 0)
}

/// The highest descriptor number [`start_isolated`] goes through.
// shortcut: one call per number up to the limit; read the open ones instead if a descriptor above
// this ever shows up.
#[cfg(unix)]
const MAX_SWEPT_FD: libc::c_int = 65_536;

/// Makes the child lead its own session (its own process group, and no controlling terminal that an
/// interactive shell could stop on) and keep only its standard descriptors.
///
/// `std` and the libraries here mark what they open close-on-exec, but on macOS some do so only
/// after opening, so another thread's spawn can slip in between. Descriptors are marked rather
/// than closed, which leaves the pipe `std` reports a failed exec on working until the exec.
#[cfg(unix)]
pub(crate) fn start_isolated(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt as _;
    // SAFETY: `getdtablesize` takes no arguments and never fails.
    let end = unsafe { libc::getdtablesize() }.min(MAX_SWEPT_FD);
    let isolate = move || {
        // SAFETY: `setsid` takes no arguments.
        if unsafe { libc::setsid() } == -1 {
            return Err(std::io::Error::last_os_error());
        }
        for fd in 3..end {
            // SAFETY: takes plain values; on a number that is not open it only fails.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        Ok(())
    };
    // SAFETY: the closure runs between fork and exec, where it only calls `setsid` and `fcntl`,
    // which are async-signal-safe, and reads `errno`; it allocates and locks nothing.
    unsafe { command.pre_exec(isolate) };
}
