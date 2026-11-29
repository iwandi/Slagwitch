//! Input devices and action mapping (spec 10 §3.3, §3.4). No engine dependencies besides the
//! config types: the window feeds raw events, `Devices` keeps keyboard, mouse and gamepad state
//! (XInput, loaded at run time), and `ActionMap` turns a device set and a scheme from
//! `input/*.ron` into one value per action, with button edges. Allocation-free per frame.
mod xinput;

use se_schema::gameplay::{ActionKind, Binding, Input};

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

/// Virtual-key code of a key name (see `se_schema::gameplay::Binding`).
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

/// Which devices drive one player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The keyboard and the mouse.
    KeyboardMouse,
    /// Gamepad k.
    Pad(usize),
    /// Every device (single-player mode): the strongest input per action wins.
    All,
}

/// One action's value.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ActionValue {
    pub kind: Option<ActionKind>,
    /// Button bits (`BTN_*`), or 0.
    pub bits: u32,
    pub axis: [f32; 2],
}

pub const BTN_HELD: u32 = 1;
pub const BTN_PRESSED: u32 = 2;
pub const BTN_RELEASED: u32 = 4;

/// A binding resolved to codes.
#[derive(Clone, Debug)]
enum Bind {
    Key(u32),
    Keys1D(u32, u32),
    Keys2D([u32; 4]),
    Mouse(u8),
    Cursor,
    CursorFrom,
    Stick(bool, f32),
    Trigger(bool, f32),
    Pad(u16),
    Any(Vec<Bind>),
}

impl Bind {
    fn of(b: &Binding) -> Result<Bind, String> {
        let key = |k: &str| key_code(k).ok_or_else(|| format!("unknown key \"{k}\""));
        let side = |s: &str| match s {
            "Left" => Ok(false),
            "Right" => Ok(true),
            _ => Err(format!("unknown side \"{s}\" (Left, Right)")),
        };
        Ok(match b {
            Binding::Key(k) => Bind::Key(key(k)?),
            Binding::Keys1D { neg, pos } => Bind::Keys1D(key(neg)?, key(pos)?),
            Binding::Keys2D { up, down, left, right } => Bind::Keys2D([key(up)?, key(down)?, key(left)?, key(right)?]),
            Binding::Mouse(m) => Bind::Mouse(match m.as_str() {
                "Left" => 0,
                "Right" => 1,
                "Middle" => 2,
                _ => return Err(format!("unknown mouse button \"{m}\"")),
            }),
            Binding::Cursor => Bind::Cursor,
            Binding::CursorFrom { .. } => Bind::CursorFrom,
            Binding::Stick { side: s, deadzone } => Bind::Stick(side(s)?, *deadzone as f32),
            Binding::Trigger { side: s, threshold } => Bind::Trigger(side(s)?, *threshold as f32),
            Binding::Pad(p) => Bind::Pad(pad_button(p).ok_or_else(|| format!("unknown pad button \"{p}\""))?),
            Binding::Any(v) => Bind::Any(v.iter().map(Bind::of).collect::<Result<_, _>>()?),
        })
    }

    /// The binding's raw value: (pressed-ness in [0, 1], axis). Keyboard and mouse bindings read
    /// nothing for a pad source and the reverse.
    fn read(&self, d: &Devices, src: Source, anchor: Option<[f32; 2]>) -> (f32, [f32; 2]) {
        let kbm = matches!(src, Source::KeyboardMouse | Source::All);
        let pads: &[Pad] = match src {
            Source::Pad(k) => std::slice::from_ref(&d.pads[k.min(PADS - 1)]),
            Source::All => &d.pads,
            Source::KeyboardMouse => &[],
        };
        let k = |vk: u32| if kbm && d.key(vk) { 1.0 } else { 0.0 };
        let strongest =
            |vals: &mut dyn Iterator<Item = (f32, [f32; 2])>| vals.fold((0.0f32, [0.0f32; 2]), |a, b| if b.0 > a.0 { b } else { a });
        match self {
            Bind::Key(vk) => (k(*vk), [k(*vk), 0.0]),
            Bind::Keys1D(neg, pos) => {
                let v = k(*pos) - k(*neg);
                (v.abs(), [v, 0.0])
            }
            Bind::Keys2D([up, down, left, right]) => {
                let mut v = [k(*right) - k(*left), k(*up) - k(*down)];
                let l = (v[0] * v[0] + v[1] * v[1]).sqrt();
                if l > 1.0 {
                    v = [v[0] / l, v[1] / l];
                }
                (l.min(1.0), v)
            }
            Bind::Mouse(b) => {
                let v = if kbm && d.mouse(*b) { 1.0 } else { 0.0 };
                (v, [v, 0.0])
            }
            Bind::Cursor if kbm => (1.0, d.cursor_ndc()),
            Bind::CursorFrom if kbm => match anchor {
                Some(a) => {
                    let c = d.cursor_ndc();
                    let v = [c[0] - a[0], c[1] - a[1]];
                    let l = (v[0] * v[0] + v[1] * v[1]).sqrt();
                    if l > 1e-4 { (1.0, [v[0] / l, v[1] / l]) } else { (0.0, [0.0; 2]) }
                }
                None => (0.0, [0.0; 2]),
            },
            Bind::Cursor | Bind::CursorFrom => (0.0, [0.0; 2]),
            Bind::Stick(right, dead) => strongest(&mut pads.iter().filter(|p| p.connected).map(|p| {
                let s = if *right { p.right } else { p.left };
                let l = (s[0] * s[0] + s[1] * s[1]).sqrt();
                if l <= *dead || l == 0.0 {
                    (0.0, [0.0; 2])
                } else {
                    // radial deadzone, rescaled so the edge of the dead zone reads 0
                    let m = ((l - dead) / (1.0 - dead)).min(1.0);
                    (m, [s[0] / l * m, s[1] / l * m])
                }
            })),
            Bind::Trigger(right, threshold) => strongest(&mut pads.iter().filter(|p| p.connected).map(|p| {
                let t = if *right { p.rt } else { p.lt };
                let v = if t > *threshold { t } else { 0.0 };
                (v, [v, 0.0])
            })),
            Bind::Pad(bits) => {
                let v = if pads.iter().any(|p| p.connected && p.buttons & bits != 0) { 1.0 } else { 0.0 };
                (v, [v, 0.0])
            }
            Bind::Any(v) => strongest(&mut v.iter().map(|b| b.read(d, src, anchor))),
        }
    }
}

/// The actions of `input/*.ron` and their schemes, resolved; per player the previous button state
/// for edges.
pub struct ActionMap {
    /// (name, kind) in name order (the `PlayerInput` field order).
    pub actions: Vec<(String, ActionKind)>,
    schemes: Vec<(String, Vec<Option<Bind>>)>,
}

impl ActionMap {
    pub fn new(input: &Input) -> Result<ActionMap, String> {
        let actions: Vec<(String, ActionKind)> = input.actions.iter().map(|(n, k)| (n.clone(), *k)).collect();
        let mut schemes = Vec::new();
        for (name, binds) in &input.schemes {
            let mut row = vec![None; actions.len()];
            for (action, b) in binds {
                let k = actions.iter().position(|a| &a.0 == action).ok_or_else(|| format!("scheme {name}: no action {action}"))?;
                row[k] = Some(Bind::of(b).map_err(|e| format!("scheme {name}, {action}: {e}"))?);
            }
            schemes.push((name.clone(), row));
        }
        Ok(ActionMap { actions, schemes })
    }

    pub fn scheme(&self, name: &str) -> Option<usize> {
        self.schemes.iter().position(|s| s.0 == name)
    }

    pub fn action(&self, name: &str) -> Option<usize> {
        self.actions.iter().position(|a| a.0 == name)
    }

    /// Evaluates the schemes `schemes` for source `src` into `out` (one value per action; the
    /// strongest scheme wins). `held` keeps each button's previous state for its edges.
    pub fn eval(&self, d: &Devices, src: Source, schemes: &[usize], anchor: Option<[f32; 2]>, held: &mut [bool], out: &mut [ActionValue]) {
        for (k, (_, kind)) in self.actions.iter().enumerate() {
            let mut best = (0.0f32, [0.0f32; 2]);
            for &s in schemes {
                if let Some(Some(b)) = self.schemes.get(s).map(|x| &x.1[k]) {
                    let v = b.read(d, src, anchor);
                    if v.0 > best.0 {
                        best = v;
                    }
                }
            }
            let mut v = ActionValue { kind: Some(*kind), ..Default::default() };
            match kind {
                ActionKind::Button => {
                    let now = best.0 >= 0.5;
                    let was = held[k];
                    v.bits = if now { BTN_HELD } else { 0 }
                        | if now && !was { BTN_PRESSED } else { 0 }
                        | if !now && was { BTN_RELEASED } else { 0 };
                    held[k] = now;
                }
                ActionKind::Axis1 => v.axis = [best.1[0], 0.0],
                ActionKind::Axis2 => v.axis = best.1,
            }
            out[k] = v;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn map() -> ActionMap {
        let mut actions = BTreeMap::new();
        actions.insert("move".to_string(), ActionKind::Axis2);
        actions.insert("fire".to_string(), ActionKind::Button);
        actions.insert("aim".to_string(), ActionKind::Axis2);
        actions.insert("throttle".to_string(), ActionKind::Axis1);
        let mut kbm = BTreeMap::new();
        kbm.insert("move".into(), Binding::Keys2D { up: "W".into(), down: "S".into(), left: "A".into(), right: "D".into() });
        kbm.insert("fire".into(), Binding::Any(vec![Binding::Mouse("Left".into()), Binding::Key("Space".into())]));
        kbm.insert("aim".into(), Binding::CursorFrom { anchor: "player".into() });
        kbm.insert("throttle".into(), Binding::Keys1D { neg: "Q".into(), pos: "E".into() });
        let mut pad = BTreeMap::new();
        pad.insert("move".into(), Binding::Stick { side: "Left".into(), deadzone: 0.2 });
        pad.insert("aim".into(), Binding::Stick { side: "Right".into(), deadzone: 0.25 });
        pad.insert("fire".into(), Binding::Trigger { side: "Right".into(), threshold: 0.3 });
        pad.insert("throttle".into(), Binding::Trigger { side: "Left".into(), threshold: 0.0 });
        let mut schemes = BTreeMap::new();
        schemes.insert("keyboard_mouse".to_string(), kbm);
        schemes.insert("gamepad".to_string(), pad);
        ActionMap::new(&Input { actions, schemes }).unwrap()
    }

    #[test]
    fn keyboard_and_mouse_bindings() {
        let (m, mut d) = (map(), Devices::headless());
        let kbm = m.scheme("keyboard_mouse").unwrap();
        let (mut held, mut out) = (vec![false; 4], vec![ActionValue::default(); 4]);
        let (mv, fire, aim, thr) =
            (m.action("move").unwrap(), m.action("fire").unwrap(), m.action("aim").unwrap(), m.action("throttle").unwrap());
        d.feed(RawEvent::Resize(200, 100));
        d.feed(RawEvent::Key(key_code("W").unwrap(), true));
        d.feed(RawEvent::Key(key_code("D").unwrap(), true));
        d.feed(RawEvent::Key(key_code("E").unwrap(), true));
        d.feed(RawEvent::MouseMove(200, 50)); // right edge, middle height
        m.eval(&d, Source::KeyboardMouse, &[kbm], Some([0.0, 0.0]), &mut held, &mut out);
        let s = std::f32::consts::FRAC_1_SQRT_2;
        assert!((out[mv].axis[0] - s).abs() < 1e-6 && (out[mv].axis[1] - s).abs() < 1e-6, "diagonal normalized");
        assert_eq!(out[aim].axis, [1.0, 0.0], "cursor direction from the anchor");
        assert_eq!(out[thr].axis[0], 1.0);
        assert_eq!(out[fire].bits, 0);
        // edges over frames: press, hold, release
        let mut bits = Vec::new();
        for down in [true, true, false, false] {
            d.begin_frame();
            d.feed(RawEvent::MouseButton(0, down));
            m.eval(&d, Source::KeyboardMouse, &[kbm], None, &mut held, &mut out);
            bits.push(out[fire].bits);
        }
        assert_eq!(bits, [BTN_HELD | BTN_PRESSED, BTN_HELD, BTN_RELEASED, 0]);
        // focus loss releases everything
        d.feed(RawEvent::FocusLost);
        m.eval(&d, Source::KeyboardMouse, &[kbm], None, &mut held, &mut out);
        assert_eq!(out[mv].axis, [0.0, 0.0]);
        // a pad source does not read the keyboard
        d.feed(RawEvent::Key(key_code("W").unwrap(), true));
        m.eval(&d, Source::Pad(0), &[kbm], None, &mut held, &mut out);
        assert_eq!(out[mv].axis, [0.0, 0.0]);
    }

    #[test]
    fn gamepad_bindings_and_single_player_merge() {
        let (m, mut d) = (map(), Devices::headless());
        let (kbm, pad) = (m.scheme("keyboard_mouse").unwrap(), m.scheme("gamepad").unwrap());
        let (mut held, mut out) = (vec![false; 4], vec![ActionValue::default(); 4]);
        let (mv, fire) = (m.action("move").unwrap(), m.action("fire").unwrap());
        d.set_pad(1, Pad { connected: true, left: [0.1, 0.1], rt: 0.9, ..Default::default() });
        m.eval(&d, Source::Pad(1), &[pad], None, &mut held, &mut out);
        assert_eq!(out[mv].axis, [0.0, 0.0], "inside the dead zone");
        assert_eq!(out[fire].bits, BTN_HELD | BTN_PRESSED);
        d.set_pad(1, Pad { connected: true, left: [0.0, 1.0], ..Default::default() });
        m.eval(&d, Source::Pad(1), &[pad], None, &mut held, &mut out);
        assert_eq!(out[mv].axis, [0.0, 1.0], "full deflection");
        assert_eq!(out[fire].bits, BTN_RELEASED);
        // pad 0 is not pad 1
        m.eval(&d, Source::Pad(0), &[pad], None, &mut held, &mut out);
        assert_eq!(out[mv].axis, [0.0, 0.0]);
        // single player: every device through every scheme, the strongest wins
        d.feed(RawEvent::Key(key_code("A").unwrap(), true));
        d.set_pad(1, Pad { connected: true, left: [0.0, 0.5], ..Default::default() });
        m.eval(&d, Source::All, &[kbm, pad], None, &mut held, &mut out);
        assert_eq!(out[mv].axis, [-1.0, 0.0], "the key beats the half-deflected stick");
    }

    #[test]
    fn key_names() {
        assert_eq!((key_code("A"), key_code("7"), key_code("F12"), key_code("Space")), (Some(0x41), Some(0x37), Some(0x7B), Some(0x20)));
        assert_eq!(key_code("Nope"), None);
        assert_eq!(pad_button("Start"), Some(0x10));
    }
}
