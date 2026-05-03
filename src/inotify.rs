//! Thin libc bindings for inotify, kept here so the bins don't pull
//! anything heavier than `ququmatz` + std. This is x86_64 Linux-only,
//! same constraint as ququmatz itself.
//!
//! We only expose the four calls each sketch needs: `init1`, `add_watch`,
//! `read_events` (for the baseline + collapsed bins; the iouring bin
//! parses raw bytes itself after a uring read), and `close`.

use std::ffi::CString;
use std::io;
use std::os::fd::RawFd;
use std::path::Path;

pub const IN_MODIFY: u32 = 0x0000_0002;
pub const IN_CREATE: u32 = 0x0000_0100;
pub const IN_DELETE: u32 = 0x0000_0200;
pub const IN_MOVED_FROM: u32 = 0x0000_0040;
pub const IN_MOVED_TO: u32 = 0x0000_0080;
pub const IN_EXCL_UNLINK: u32 = 0x0400_0000;
pub const IN_ONLYDIR: u32 = 0x0100_0000;
pub const IN_NONBLOCK: i32 = 0x0000_0800;
pub const IN_CLOEXEC: i32 = 0x0008_0000;

pub const CORE_MASK: u32 = IN_MODIFY | IN_CREATE | IN_DELETE | IN_MOVED_FROM | IN_MOVED_TO;

#[repr(C)]
#[derive(Debug)]
pub struct InotifyEventHeader {
    pub wd: i32,
    pub mask: u32,
    pub cookie: u32,
    pub len: u32,
}

pub const HEADER_SIZE: usize = core::mem::size_of::<InotifyEventHeader>();

unsafe extern "C" {
    fn inotify_init1(flags: i32) -> i32;
    fn inotify_add_watch(fd: i32, pathname: *const u8, mask: u32) -> i32;
    fn read(fd: i32, buf: *mut u8, count: usize) -> isize;
    fn close(fd: i32) -> i32;
    #[link_name = "__errno_location"]
    fn errno_location() -> *mut i32;
}

fn errno() -> i32 {
    unsafe { *errno_location() }
}

pub fn init(non_blocking: bool) -> io::Result<RawFd> {
    let mut flags = IN_CLOEXEC;
    if non_blocking {
        flags |= IN_NONBLOCK;
    }
    let fd = unsafe { inotify_init1(flags) };
    if fd < 0 {
        Err(io::Error::from_raw_os_error(errno()))
    } else {
        Ok(fd)
    }
}

pub fn add_watch(fd: RawFd, path: &Path, mask: u32) -> io::Result<i32> {
    let c = CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path has nul byte"))?;
    let wd = unsafe { inotify_add_watch(fd, c.as_ptr() as *const u8, mask) };
    if wd < 0 {
        Err(io::Error::from_raw_os_error(errno()))
    } else {
        Ok(wd)
    }
}

pub fn read_into(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
    let n = unsafe { read(fd, buf.as_mut_ptr(), buf.len()) };
    if n < 0 {
        Err(io::Error::from_raw_os_error(errno()))
    } else {
        Ok(n as usize)
    }
}

pub fn close_fd(fd: RawFd) {
    unsafe {
        let _ = close(fd);
    }
}

/// Walk a buffer returned by `read()` and yield each event.
///
/// Each event is the fixed header plus a NUL-terminated `name` of
/// length `len` (already padded by the kernel for alignment). We slice
/// off trailing NULs to get the actual filename.
pub fn parse_events(buf: &[u8], mut sink: impl FnMut(&InotifyEventHeader, &[u8])) {
    let mut off = 0;
    while off + HEADER_SIZE <= buf.len() {
        // SAFETY: header layout is stable and we just bounds-checked.
        let hdr = unsafe { &*(buf.as_ptr().add(off) as *const InotifyEventHeader) };
        let name_start = off + HEADER_SIZE;
        let name_end = name_start + hdr.len as usize;
        if name_end > buf.len() {
            break;
        }
        let name = &buf[name_start..name_end];
        let name = match name.iter().position(|&b| b == 0) {
            Some(n) => &name[..n],
            None => name,
        };
        sink(hdr, name);
        off = name_end;
    }
}
