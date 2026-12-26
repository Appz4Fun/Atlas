#![cfg(unix)]
// Use the off_t ABI and MAP_ANON values for the tested Unix targets only.
#![cfg(all(
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos")
))]

use std::ffi::{c_int, c_void};
use std::ptr::null_mut;
use yenc_avx512::{Backend, YencDecoder};

unsafe extern "C" {
    fn getpagesize() -> c_int;
    fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, offset: i64) -> *mut c_void;
    fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> c_int;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
}

struct Guard {
    base: *mut u8,
    page: usize,
}

impl Guard {
    fn new() -> Self {
        const MAP_PRIVATE: c_int = 2;
        const PROT_READ_WRITE: c_int = 3;
        const PROT_NONE: c_int = 0;
        #[cfg(target_os = "linux")]
        const MAP_ANON: c_int = 0x20;
        #[cfg(target_os = "macos")]
        const MAP_ANON: c_int = 0x1000;
        // SAFETY: request a new private mapping and protect its second page.
        unsafe {
            let page = getpagesize();
            assert!(page >= 129);
            let page = page as usize;
            let mapping = mmap(null_mut(), page * 2, PROT_READ_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
            assert_ne!(mapping as isize, -1);
            assert!(!mapping.is_null());
            let guard = Self { base: mapping.cast(), page };
            assert_eq!(mprotect(guard.base.add(page).cast(), page, PROT_NONE), 0);
            guard
        }
    }

    fn tail(&mut self, len: usize) -> &mut [u8] {
        assert!(len <= self.page);
        // SAFETY: exclusively borrowed, initialized first page only.
        unsafe { std::slice::from_raw_parts_mut(self.base.add(self.page - len), len) }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: this instance owns the entire two-page mapping.
        unsafe {
            munmap(self.base.cast(), self.page * 2);
        }
    }
}

#[test]
fn guard_pages() {
    let mut source = Guard::new();
    let mut sink = Guard::new();
    for n in 0..=129 {
        let input = source.tail(n);
        for pattern in [&b"A"[..], b"..\r\n==X=.\rY\r\n", b".\r\n", b"\r\n"] {
            for (i, b) in input.iter_mut().enumerate() {
                *b = pattern[i % pattern.len()];
            }
            for cap in 0..=129 {
                let output = sink.tail(cap);
                output.fill(0xa5);
                let mut control = [0xa5; 129];
                let mut d = YencDecoder::with_backend(Backend::Avx512);
                let mut s = YencDecoder::with_backend(Backend::Scalar);
                assert_eq!(d.update(input, output), s.update(input, &mut control[..cap]));
                assert_eq!(output, &control[..cap]);
                assert_eq!(d.finish(output), s.finish(&mut control[..cap]));
                assert_eq!(output, &control[..cap]);
            }
        }
    }
}
