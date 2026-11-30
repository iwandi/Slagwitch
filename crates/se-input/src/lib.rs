//! Input devices (spec 10 §3.3, spec 14 §6). No engine dependencies: the window feeds raw
//! events, `Devices` keeps keyboard, mouse and gamepad state (XInput, loaded at run time) and
//! hands it out as a `DeviceState`, which the app writes into the input module's `InputDevices`
//! singleton. Action mapping, join-in and AI fill are the gameplay module's Slang jobs.
//! Allocation-free per frame.
mod xinput;

/// A raw event from the window (Win32 messages, already decoded).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RawEvent {
    /// Virtual-key code, down or up.
    Key(u32, bool),
    /// Cursor in client pixels.
    MouseMove(i32, i32),
    /// 0 left, 1 right, 2 middle.
    MouseButton(u8, bool),
    /// Wheel notches (positive away from the user).
    Wheel(f32),
    /// The window lost focus: every key and button is released.
    FocusLost,
    /// The client area's size in pixels.
    Resize(u32, u32),
}

/// Virtual-key code of a key name (the names of `input/*.ron` bindings).
pub fn key_code(name: &str) -> Option<u32> {
    let b = name.as_bytes();
    if b.len() == 1 && (b[0].is_ascii_uppercase() || b[0].is_ascii_digit()) {
        return Some(b[0] as u32);
    }
    if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<u32>().ok())
        && (1..=12).contains(&n)
    {
        return Some(0x6F + n);
    }
    Some(match name {
        "Space" => 0x20,
        "Enter" => 0x0D,
        "Escape" => 0x1B,
        "Tab" => 0x09,
        "Backspace" => 0x08,
        "Shift" => 0x10,
        "Control" => 0x11,
        "Alt" => 0x12,
        "Left" => 0x25,
        "Up" => 0x26,
        "Right" => 0x27,
        "Down" => 0x28,
        "LShift" => 0xA0,
        "RShift" => 0xA1,
        "LControl" => 0xA2,
        "RControl" => 0xA3,
        _ => return None,
    })
}

/// XInput button bits.
pub fn pad_button(name: &str) -> Option<u16> {
    Some(match name {
        "DUp" => 0x0001,
        "DDown" => 0x0002,
        "DLeft" => 0x0004,
        "DRight" => 0x0008,
        "Start" => 0x0010,
        "Back" => 0x0020,
        "LS" => 0x0040,
        "RS" => 0x0080,
        "LB" => 0x0100,
        "RB" => 0x0200,
        "A" => 0x1000,
        "B" => 0x2000,
        "X" => 0x4000,
        "Y" => 0x8000,
        _ => return None,
    })
}

/// One gamepad's state: sticks in [-1, 1] (y up), triggers in [0, 1].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pad {
    pub connected: bool,
    pub buttons: u16,
    pub left: [f32; 2],
    pub right: [f32; 2],
    pub lt: f32,
    pub rt: f32,
}

pub const PADS: usize = 4;

/// Keyboard, mouse and gamepad state. `begin_frame` keeps the previous state for edges; feed the
/// frame's raw events, then poll the pads.
pub struct Devices {
    keys: [bool; 256],
    keys_prev: [bool; 256],
    buttons: [bool; 3],
    buttons_prev: [bool; 3],
    pub cursor: [i32; 2],
    pub client: [u32; 2],
    pub wheel: f32,
    pub pads: [Pad; PADS],
    pads_prev: [Pad; PADS],
    /// Any keyboard or mouse input this frame (for join-in and the last-used device).
    pub kbm_active: bool,
    xinput: Option<xinput::XInput>,
}

impl Default for Devices {
    fn default() -> Self {
        Devices::new()
    }
}

impl Devices {
    /// Devices with XInput if the system has it.
    pub fn new() -> Devices {
        Devices {
            keys: [false; 256],
            keys_prev: [false; 256],
            buttons: [false; 3],
            buttons_prev: [false; 3],
            cursor: [0; 2],
            client: [1; 2],
            wheel: 0.0,
            pads: [Pad::default(); PADS],
            pads_prev: [Pad::default(); PADS],
            kbm_active: false,
            xinput: xinput::XInput::load(),
        }
    }

    /// Without XInput (tests: pads are set with `set_pad`).
    pub fn headless() -> Devices {
        Devices { xinput: None, ..Devices::new() }
    }

    pub fn has_xinput(&self) -> bool {
        self.xinput.is_some()
    }

    pub fn begin_frame(&mut self) {
        self.keys_prev = self.keys;
        self.buttons_prev = self.buttons;
        self.pads_prev = self.pads;
        self.wheel = 0.0;
        self.kbm_active = false;
    }

    pub fn feed(&mut self, e: RawEvent) {
        match e {
            RawEvent::Key(vk, down) => {
                self.keys[(vk & 0xFF) as usize] = down;
                self.kbm_active |= down;
            }
            RawEvent::MouseMove(x, y) => self.cursor = [x, y],
            RawEvent::MouseButton(b, down) => {
                self.buttons[b.min(2) as usize] = down;
                self.kbm_active |= down;
            }
            RawEvent::Wheel(w) => self.wheel += w,
            RawEvent::FocusLost => {
                self.keys = [false; 256];
                self.buttons = [false; 3];
            }
            RawEvent::Resize(w, h) => self.client = [w.max(1), h.max(1)],
        }
    }

    /// Reads the connected gamepads (XInput).
    pub fn poll_pads(&mut self) {
        if let Some(x) = &self.xinput {
            for (k, pad) in self.pads.iter_mut().enumerate() {
                *pad = x.get(k as u32);
            }
        }
    }

    pub fn set_pad(&mut self, k: usize, pad: Pad) {
        self.pads[k] = pad;
    }

    pub fn key(&self, vk: u32) -> bool {
        self.keys[(vk & 0xFF) as usize]
    }
    pub fn key_pressed(&self, vk: u32) -> bool {
        let i = (vk & 0xFF) as usize;
        self.keys[i] && !self.keys_prev[i]
    }
    pub fn mouse(&self, b: u8) -> bool {
        self.buttons[b.min(2) as usize]
    }
    /// Pad `k`'s button became pressed this frame.
    pub fn pad_pressed(&self, k: usize, bits: u16) -> bool {
        self.pads[k].buttons & bits != 0 && self.pads_prev[k].buttons & bits == 0
    }
    /// Pad `k` connected or disconnected this frame.
    pub fn pad_changed(&self, k: usize) -> bool {
        self.pads[k].connected != self.pads_prev[k].connected
    }
    /// The cursor in normalized device coordinates (x right, y up).
    pub fn cursor_ndc(&self) -> [f32; 2] {
        [self.cursor[0] as f32 / self.client[0] as f32 * 2.0 - 1.0, 1.0 - self.cursor[1] as f32 / self.client[1] as f32 * 2.0]
    }
}

/// The devices' state as the input module's `InputDevices` holds it (spec 14 §6): key bits
/// (256, by virtual-key code) now and last frame, mouse buttons (bit 0 left, 1 right, 2 middle),
/// the cursor in NDC, the wheel, whether the keyboard or mouse was used this frame, and per pad
/// (lane k): connected bits, buttons now and last frame, sticks and triggers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DeviceState {
    pub keys: [u32; 8],
    pub keys_prev: [u32; 8],
    pub mouse: u32,
    pub mouse_prev: u32,
    pub cursor: [f32; 2],
    pub wheel: f32,
    pub kbm_active: u32,
    pub connected: u32,
    pub connected_prev: u32,
    pub buttons: [u32; 4],
    pub buttons_prev: [u32; 4],
    pub left_x: [f32; 4],
    pub left_y: [f32; 4],
    pub right_x: [f32; 4],
    pub right_y: [f32; 4],
    pub lt: [f32; 4],
    pub rt: [f32; 4],
}

impl Devices {
    /// This frame's state (after the events and `poll_pads`).
    pub fn state(&self) -> DeviceState {
        let bits = |k: &[bool; 256]| {
            let mut w = [0u32; 8];
            for (i, &d) in k.iter().enumerate() {
                w[i >> 5] |= (d as u32) << (i & 31);
            }
            w
        };
        let mouse = |b: &[bool; 3]| b.iter().enumerate().fold(0u32, |m, (i, &d)| m | (d as u32) << i);
        let mut s = DeviceState {
            keys: bits(&self.keys),
            keys_prev: bits(&self.keys_prev),
            mouse: mouse(&self.buttons),
            mouse_prev: mouse(&self.buttons_prev),
            cursor: self.cursor_ndc(),
            wheel: self.wheel,
            kbm_active: self.kbm_active as u32,
            ..Default::default()
        };
        for k in 0..PADS {
            let (p, q) = (&self.pads[k], &self.pads_prev[k]);
            s.connected |= (p.connected as u32) << k;
            s.connected_prev |= (q.connected as u32) << k;
            s.buttons[k] = p.buttons as u32;
            s.buttons_prev[k] = q.buttons as u32;
            s.left_x[k] = p.left[0];
            s.left_y[k] = p.left[1];
            s.right_x[k] = p.right[0];
            s.right_y[k] = p.right[1];
            s.lt[k] = p.lt;
            s.rt[k] = p.rt;
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names() {
        assert_eq!((key_code("A"), key_code("7"), key_code("F12"), key_code("Space")), (Some(0x41), Some(0x37), Some(0x7B), Some(0x20)));
        assert_eq!(key_code("Nope"), None);
        assert_eq!(pad_button("Start"), Some(0x10));
    }

    #[test]
    fn state_bits_and_edges() {
        let mut d = Devices::headless();
        d.feed(RawEvent::Resize(200, 100));
        d.feed(RawEvent::Key(key_code("D").unwrap(), true));
        d.feed(RawEvent::MouseButton(1, true));
        d.feed(RawEvent::MouseMove(150, 25));
        d.set_pad(2, Pad { connected: true, buttons: 0x1000, left: [0.5, -1.0], rt: 0.75, ..Default::default() });
        let s = d.state();
        assert_eq!(s.keys[0x44 >> 5], 1 << (0x44 & 31));
        assert_eq!((s.mouse, s.kbm_active, s.cursor), (2, 1, [0.5, 0.5]));
        assert_eq!((s.connected, s.buttons[2], s.left_x[2], s.left_y[2], s.rt[2]), (4, 0x1000, 0.5, -1.0, 0.75));
        d.begin_frame();
        let s = d.state();
        assert_eq!((s.keys_prev[0x44 >> 5], s.mouse_prev, s.connected_prev, s.kbm_active), (1 << (0x44 & 31), 2, 4, 0));
    }
}
