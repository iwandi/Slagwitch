//! XInput gamepads, loaded at run time (`xinput1_4.dll`, else `xinput9_1_0.dll`), so a system
//! without it simply has no pads.
use crate::Pad;

#[repr(C)]
#[derive(Default)]
struct Gamepad {
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    thumb_lx: i16,
    thumb_ly: i16,
    thumb_rx: i16,
    thumb_ry: i16,
}

#[repr(C)]
#[derive(Default)]
struct State {
    packet: u32,
    pad: Gamepad,
}

type GetState = unsafe extern "system" fn(u32, *mut State) -> u32;

pub struct XInput {
    get: GetState,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> isize;
    fn GetProcAddress(module: isize, name: *const u8) -> *const core::ffi::c_void;
}

impl XInput {
    #[cfg(windows)]
    pub fn load() -> Option<XInput> {
        for dll in ["xinput1_4.dll", "xinput9_1_0.dll"] {
            let wide: Vec<u16> = dll.encode_utf16().chain([0]).collect();
            let m = unsafe { LoadLibraryW(wide.as_ptr()) };
            if m == 0 {
                continue;
            }
            let p = unsafe { GetProcAddress(m, c"XInputGetState".as_ptr() as *const u8) };
            if !p.is_null() {
                return Some(XInput { get: unsafe { std::mem::transmute::<*const core::ffi::c_void, GetState>(p) } });
            }
        }
        None
    }

    #[cfg(not(windows))]
    pub fn load() -> Option<XInput> {
        None
    }

    /// Pad `k`'s state (disconnected: all zero).
    pub fn get(&self, k: u32) -> Pad {
        let mut s = State::default();
        if unsafe { (self.get)(k, &mut s) } != 0 {
            return Pad::default();
        }
        let stick = |x: i16, y: i16| [(x as f32 / 32767.0).clamp(-1.0, 1.0), (y as f32 / 32767.0).clamp(-1.0, 1.0)];
        Pad {
            connected: true,
            buttons: s.pad.buttons,
            left: stick(s.pad.thumb_lx, s.pad.thumb_ly),
            right: stick(s.pad.thumb_rx, s.pad.thumb_ry),
            lt: s.pad.left_trigger as f32 / 255.0,
            rt: s.pad.right_trigger as f32 / 255.0,
        }
    }
}
