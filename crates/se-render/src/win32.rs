//! Minimal raw Win32 window (no windowing crate). One window per process.
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

pub type Hwnd = isize;
pub type Hinstance = isize;

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    wnd_proc: Option<unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize>,
    cls_extra: i32,
    wnd_extra: i32,
    instance: Hinstance,
    icon: isize,
    cursor: isize,
    background: isize,
    menu_name: *const u16,
    class_name: *const u16,
    icon_sm: isize,
}

#[repr(C)]
#[derive(Default)]
struct Msg {
    hwnd: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: [i32; 2],
    private: u32,
}

#[repr(C)]
#[derive(Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassExW(wc: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: Hwnd,
        menu: isize,
        inst: Hinstance,
        param: *mut c_void,
    ) -> Hwnd;
    fn DefWindowProcW(h: Hwnd, msg: u32, w: usize, l: isize) -> isize;
    fn PeekMessageW(msg: *mut Msg, h: Hwnd, min: u32, max: u32, remove: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn PostQuitMessage(code: i32);
    fn GetClientRect(h: Hwnd, r: *mut Rect) -> i32;
    fn AdjustWindowRect(r: *mut Rect, style: u32, menu: i32) -> i32;
    fn LoadCursorW(inst: Hinstance, name: *const u16) -> isize;
    fn DestroyWindow(h: Hwnd) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Hinstance;
}

const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const CW_USEDEFAULT: i32 = 0x8000_0000u32 as i32;
const PM_REMOVE: u32 = 1;
const WM_DESTROY: u32 = 0x0002;
const WM_SIZE: u32 = 0x0005;
const WM_CLOSE: u32 = 0x0010;
const WM_QUIT: u32 = 0x0012;
const IDC_ARROW: usize = 32512;

static CLOSE: AtomicBool = AtomicBool::new(false);
static RESIZED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn wnd_proc(h: Hwnd, msg: u32, w: usize, l: isize) -> isize {
    match msg {
        WM_CLOSE => {
            CLOSE.store(true, Ordering::Relaxed);
            0
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        WM_SIZE => {
            RESIZED.store(true, Ordering::Relaxed);
            0
        }
        _ => unsafe { DefWindowProcW(h, msg, w, l) },
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub struct Window {
    pub hwnd: Hwnd,
    pub hinstance: Hinstance,
}

impl Window {
    pub fn new(title: &str, width: i32, height: i32) -> Window {
        unsafe {
            let hinstance = GetModuleHandleW(std::ptr::null());
            let class = wide("SlangEngR0");
            let wc = WndClassExW {
                cb_size: size_of::<WndClassExW>() as u32,
                style: 0x3, // CS_HREDRAW | CS_VREDRAW
                wnd_proc: Some(wnd_proc),
                cls_extra: 0,
                wnd_extra: 0,
                instance: hinstance,
                icon: 0,
                cursor: LoadCursorW(0, IDC_ARROW as *const u16),
                background: 0,
                menu_name: std::ptr::null(),
                class_name: class.as_ptr(),
                icon_sm: 0,
            };
            assert!(RegisterClassExW(&wc) != 0, "RegisterClassExW failed");
            let mut r = Rect { left: 0, top: 0, right: width, bottom: height };
            AdjustWindowRect(&mut r, WS_OVERLAPPEDWINDOW, 0);
            let title = wide(title);
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                r.right - r.left,
                r.bottom - r.top,
                0,
                0,
                hinstance,
                std::ptr::null_mut(),
            );
            assert!(hwnd != 0, "CreateWindowExW failed");
            Window { hwnd, hinstance }
        }
    }

    /// Pumps pending messages. Returns false once the window should close.
    pub fn pump(&self) -> bool {
        unsafe {
            let mut msg = Msg::default();
            while PeekMessageW(&mut msg, 0, 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_QUIT {
                    CLOSE.store(true, Ordering::Relaxed);
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        !CLOSE.load(Ordering::Relaxed)
    }

    pub fn take_resized(&self) -> bool {
        RESIZED.swap(false, Ordering::Relaxed)
    }

    pub fn client_size(&self) -> (u32, u32) {
        let mut r = Rect::default();
        unsafe { GetClientRect(self.hwnd, &mut r) };
        ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}
