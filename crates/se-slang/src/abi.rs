//! Slang CPU entry ABI (spec 02 §2.2) and kernel DLL loading.
use std::ffi::c_void;
use std::path::Path;

/// `ComputeVaryingInput`: group range `[start, end)`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VaryingInput {
    pub start_group: [u32; 3],
    pub end_group: [u32; 3],
}

impl VaryingInput {
    /// One group: what every generated `numthreads(1)` batch entry is called with.
    pub const ONE: VaryingInput = VaryingInput { start_group: [0; 3], end_group: [1; 3] };
}

/// `void name(ComputeVaryingInput*, void* entryPointParams, void* globalParams)`.
pub type ComputeFn = unsafe extern "C" fn(*mut VaryingInput, *mut c_void, *mut c_void);

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn LoadLibraryW(name: *const u16) -> *mut c_void;
        pub fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
        pub fn FreeLibrary(module: *mut c_void) -> i32;
        pub fn GetLastError() -> u32;
    }
}

/// A loaded kernel library (`.dll`). Entry pointers are valid while it is alive.
pub struct Library {
    handle: *mut c_void,
}

// The library handle is process-global; using it from any thread is fine.
unsafe impl Send for Library {}
unsafe impl Sync for Library {}

impl Library {
    #[cfg(windows)]
    pub fn load(path: &Path) -> Result<Library, String> {
        let w: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain(Some(0)).collect();
        let handle = unsafe { sys::LoadLibraryW(w.as_ptr()) };
        if handle.is_null() {
            return Err(format!("LoadLibraryW({}) failed: error {}", path.display(), unsafe { sys::GetLastError() }));
        }
        Ok(Library { handle })
    }

    #[cfg(windows)]
    pub fn entry(&self, name: &str) -> Option<ComputeFn> {
        let c = format!("{name}\0");
        let p = unsafe { sys::GetProcAddress(self.handle, c.as_ptr()) };
        (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, ComputeFn>(p) })
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            sys::FreeLibrary(self.handle);
        }
    }
}
