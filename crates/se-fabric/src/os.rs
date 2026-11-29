//! Virtual memory: reserve an address range, commit/decommit pages, release.
//! The only OS calls the fabric makes (spec 01 §1).

#[cfg(windows)]
mod imp {
    use core::ffi::c_void;
    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    #[allow(dead_code)]
    const MEM_DECOMMIT: u32 = 0x4000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_NOACCESS: u32 = 0x01;
    const PAGE_READWRITE: u32 = 0x04;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(addr: *mut c_void, size: usize, ty: u32, protect: u32) -> *mut c_void;
        fn VirtualFree(addr: *mut c_void, size: usize, ty: u32) -> i32;
    }

    /// Reserves `size` bytes aligned to `align` (power of two). Returns (base, raw, raw_size).
    pub fn reserve(size: usize, align: usize) -> Option<(*mut u8, *mut u8, usize)> {
        let raw_size = size + align;
        let raw = unsafe { VirtualAlloc(core::ptr::null_mut(), raw_size, MEM_RESERVE, PAGE_NOACCESS) } as *mut u8;
        if raw.is_null() {
            return None;
        }
        let base = ((raw as usize + align - 1) & !(align - 1)) as *mut u8;
        Some((base, raw, raw_size))
    }

    pub fn commit(ptr: *mut u8, size: usize) -> bool {
        !unsafe { VirtualAlloc(ptr as *mut c_void, size, MEM_COMMIT, PAGE_READWRITE) }.is_null()
    }

    #[allow(dead_code)]
    pub fn decommit(ptr: *mut u8, size: usize) {
        unsafe { VirtualFree(ptr as *mut c_void, size, MEM_DECOMMIT) };
    }

    pub fn release(raw: *mut u8, _raw_size: usize) {
        unsafe { VirtualFree(raw as *mut c_void, 0, MEM_RELEASE) };
    }
}

#[cfg(unix)]
mod imp {
    use core::ffi::c_void;
    const PROT_NONE: i32 = 0;
    const PROT_READ: i32 = 1;
    const PROT_WRITE: i32 = 2;
    const MAP_PRIVATE: i32 = 0x02;
    #[cfg(target_os = "linux")]
    const MAP_ANONYMOUS: i32 = 0x20;
    #[cfg(target_os = "macos")]
    const MAP_ANONYMOUS: i32 = 0x1000;
    #[cfg(target_os = "linux")]
    const MAP_NORESERVE: i32 = 0x4000;
    #[cfg(not(target_os = "linux"))]
    const MAP_NORESERVE: i32 = 0;
    const MADV_DONTNEED: i32 = 4;

    unsafe extern "C" {
        fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut c_void;
        fn munmap(addr: *mut c_void, len: usize) -> i32;
        fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
        fn madvise(addr: *mut c_void, len: usize, advice: i32) -> i32;
    }

    pub fn reserve(size: usize, align: usize) -> Option<(*mut u8, *mut u8, usize)> {
        let raw_size = size + align;
        let raw = unsafe { mmap(core::ptr::null_mut(), raw_size, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0) };
        if raw as isize == -1 {
            return None;
        }
        let raw = raw as *mut u8;
        let base = ((raw as usize + align - 1) & !(align - 1)) as *mut u8;
        Some((base, raw, raw_size))
    }

    pub fn commit(ptr: *mut u8, size: usize) -> bool {
        unsafe { mprotect(ptr as *mut c_void, size, PROT_READ | PROT_WRITE) == 0 }
    }

    #[allow(dead_code)]
    pub fn decommit(ptr: *mut u8, size: usize) {
        unsafe {
            madvise(ptr as *mut c_void, size, MADV_DONTNEED);
            mprotect(ptr as *mut c_void, size, PROT_NONE);
        }
    }

    pub fn release(raw: *mut u8, raw_size: usize) {
        unsafe { munmap(raw as *mut c_void, raw_size) };
    }
}

#[allow(unused_imports)] // decommit: used once the `fabric.decommit` policy lands (spec 01 §1)
pub use imp::{commit, decommit, release, reserve};
