//! Control 1: rayon par_iter + mmap, mimicking what fff's grep does
//! today (types.rs:575 — File::open + memmap2::Mmap::map for files
//! >=4 KiB).
//!
//! "Read" here is sum-of-bytes via mmap. Forces every page in (so
//! cold cache actually pays the IO cost) without doing real grep
//! work that would muddy the IO-vs-IO comparison.
//!
//! Usage: grep-rayon-mmap [files=N] [size_kib=K] [threads=T]

use std::time::Instant;

use fff_iouring_investigation::grep_harness::{self, GrepFixture, GrepSample};
use rayon::prelude::*;

fn parse_args() -> (usize, usize, usize) {
    let mut files = 10_000usize;
    let mut size_kib = 64usize;
    let mut threads = 0usize;
    for arg in std::env::args().skip(1) {
        if let Some(v) = arg.strip_prefix("files=") {
            files = v.parse().unwrap_or(files);
        } else if let Some(v) = arg.strip_prefix("size_kib=") {
            size_kib = v.parse().unwrap_or(size_kib);
        } else if let Some(v) = arg.strip_prefix("threads=") {
            threads = v.parse().unwrap_or(threads);
        }
    }
    (files, size_kib, threads)
}

fn main() -> std::io::Result<()> {
    let (file_count, file_size_kib, threads) = parse_args();
    if threads > 0 {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build_global()
            .expect("rayon pool init");
    }
    let used = rayon::current_num_threads();

    let cfg = GrepFixture {
        file_count,
        file_size_kib,
        ..GrepFixture::default()
    };
    let fx = grep_harness::build_fixture(&cfg)?;
    eprintln!(
        "grep-rayon-mmap(threads={used}, size={file_size_kib}KiB): {} files",
        fx.files.len(),
    );

    let mut s = GrepSample {
        files_read: fx.files.len(),
        ..Default::default()
    };

    let t = Instant::now();
    let bytes_total: u64 = fx
        .files
        .par_iter()
        .map(|p| {
            let f = match std::fs::File::open(p) {
                Ok(f) => f,
                Err(_) => return 0u64,
            };
            // SAFETY: file is owned by this iteration; mmap unmaps
            // when the Mmap drops at scope end. We only read from it.
            let mmap = match unsafe { memmap2_min::map(&f) } {
                Ok(m) => m,
                Err(_) => return 0,
            };
            // Sum every byte to force every page in. Wrapping add so
            // the optimiser can't skip the read.
            let mut acc: u64 = 0;
            for b in mmap.iter() {
                acc = acc.wrapping_add(*b as u64);
            }
            // Return bytes processed (not the checksum) so report
            // shows real bytes, not the wrapped sum.
            mmap.len() as u64
        })
        .sum();
    s.read_time = t.elapsed();
    s.bytes_read = bytes_total;

    grep_harness::report(&format!("grep-rayon-mmap-t{used}-s{file_size_kib}"), &s);
    Ok(())
}

/// Tiny inline mmap wrapper to avoid pulling in the full memmap2
/// dependency for one syscall. Same shape as memmap2::Mmap::map(&f).
mod memmap2_min {
    use std::fs::File;
    use std::io;
    use std::ops::Deref;
    use std::os::fd::AsRawFd;

    const PROT_READ: i32 = 1;
    const MAP_PRIVATE: i32 = 2;

    unsafe extern "C" {
        fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
        fn munmap(addr: *mut u8, len: usize) -> i32;
        #[link_name = "__errno_location"]
        fn errno_location() -> *mut i32;
    }

    pub struct Mmap {
        ptr: *mut u8,
        len: usize,
    }
    unsafe impl Send for Mmap {}
    unsafe impl Sync for Mmap {}

    /// # Safety
    /// File must remain a valid open fd for the lifetime of the mmap.
    pub unsafe fn map(file: &File) -> io::Result<Mmap> {
        let len = file.metadata()?.len() as usize;
        if len == 0 {
            return Ok(Mmap {
                ptr: std::ptr::null_mut(),
                len: 0,
            });
        }
        let ptr = unsafe {
            mmap(
                std::ptr::null_mut(),
                len,
                PROT_READ,
                MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        if ptr as isize == -1 {
            return Err(io::Error::from_raw_os_error(unsafe { *errno_location() }));
        }
        Ok(Mmap { ptr, len })
    }

    impl Deref for Mmap {
        type Target = [u8];
        fn deref(&self) -> &[u8] {
            if self.len == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
            }
        }
    }

    impl Drop for Mmap {
        fn drop(&mut self) {
            if self.len > 0 {
                unsafe {
                    let _ = munmap(self.ptr, self.len);
                }
            }
        }
    }
}
