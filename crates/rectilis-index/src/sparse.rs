// SPDX-License-Identifier: MIT OR Apache-2.0
//! Marks a file sparse, so that bytes written past its end do not allocate the gap. Publishing
//! writes each section from its tail, which leaves a gap up to one section long until the
//! section is filled; on NTFS a file that is not sparse has the gap allocated (zero-filled) at
//! once, and the build would hold that much disk more. Elsewhere (APFS, ext4, XFS, btrfs) holes
//! are sparse already and this does nothing.
//!
//! This is a write-side call on a file, unlike `map`, which only maps files read-only, and it
//! needs a dependency of its own, so it has its own small module rather than a place in `map.rs`.

use std::fs::File;
use std::io;

/// Marks `file` sparse. An error means the file system cannot (FAT, ReFS on some builds, some
/// network shares); the file is then written as before and only the Windows peak is higher.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn mark_sparse(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;

    let mut returned = 0u32;
    // SAFETY: the handle is open and owned by `file` for the whole call. With no input buffer
    // `FSCTL_SET_SPARSE` sets the flag, and it takes no output buffer, so both buffers are null
    // with length 0; `returned` is a valid out-pointer for the byte count and there is no
    // overlapped I/O, so nothing outlives the call.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
pub fn mark_sparse(_file: &File) -> io::Result<()> {
    Ok(())
}
