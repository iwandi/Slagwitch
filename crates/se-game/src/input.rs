//! Input config to fabric data (spec 14 §6): `input/*.ron` compiles to the gameplay module's
//! `InputBinding` and `InputRules` assets, read by the `player_slots` and `input_map` jobs; the
//! app writes the devices' state into the input module's `InputDevices` singleton. Load time
//! allocates; `DevicesWriter::write` does not.
use se_exec::runtime::Runtime;
use se_fabric::{Fabric, FieldRef, Handle};
use se_input::{DeviceState, key_code, pad_button};
use se_schema::gameplay::{Binding, Input};

/// Player.source values.
pub const SOURCE_NONE: u32 = 0;
pub const SOURCE_LOCAL: u32 = 1;
pub const SOURCE_AI: u32 = 2;
pub const SOURCE_REMOTE: u32 = 3;
/// Player.device values: the keyboard and mouse, gamepad k (`DEVICE_PAD0 + k`), every device.
pub const DEVICE_KBM: u32 = 0;
pub const DEVICE_PAD0: u32 = 1;
pub const DEVICE_ALL: u32 = 255;

/// One `InputBinding` record (C layout of the asset type).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BindingRecord {
    pub scheme: u32,
    pub action: u32,
    pub kind: u32,
    pub code: [u32; 4],
    pub param: f32,
}

/// The `InputRules` record.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RulesRecord {
    pub bindings: u32,
    pub max: u32,
    pub ai_min: u32,
    pub attract_after: u32,
    pub kbm_scheme: u32,
    pub pad_scheme: u32,
    pub join_key: u32,
    pub leave_key: u32,
    pub join_pad: u32,
    pub leave_pad: u32,
}

fn side(s: &str) -> Result<u32, String> {
    match s {
        "Left" => Ok(0),
        "Right" => Ok(1),
        _ => Err(format!("unknown side \"{s}\" (Left, Right)")),
    }
}

fn records(b: &Binding, scheme: u32, action: u32, out: &mut Vec<BindingRecord>) -> Result<(), String> {
    let key = |k: &str| key_code(k).ok_or_else(|| format!("unknown key \"{k}\""));
    let r = |kind, code: [u32; 4], param: f32| BindingRecord { scheme, action, kind, code, param };
    match b {
        Binding::Key(k) => out.push(r(1, [key(k)?, 0, 0, 0], 0.0)),
        Binding::Keys1D { neg, pos } => out.push(r(2, [key(neg)?, key(pos)?, 0, 0], 0.0)),
        Binding::Keys2D { up, down, left, right } => out.push(r(3, [key(up)?, key(down)?, key(left)?, key(right)?], 0.0)),
        Binding::Mouse(m) => {
            let b = match m.as_str() {
                "Left" => 0,
                "Right" => 1,
                "Middle" => 2,
                _ => return Err(format!("unknown mouse button \"{m}\"")),
            };
            out.push(r(4, [b, 0, 0, 0], 0.0))
        }
        Binding::Cursor => out.push(r(5, [0; 4], 0.0)),
        Binding::CursorFrom { .. } => out.push(r(6, [0; 4], 0.0)),
        Binding::Stick { side: s, deadzone } => out.push(r(7, [side(s)?, 0, 0, 0], *deadzone as f32)),
        Binding::Trigger { side: s, threshold } => out.push(r(8, [side(s)?, 0, 0, 0], *threshold as f32)),
        Binding::Pad(p) => out.push(r(9, [pad_button(p).ok_or_else(|| format!("unknown pad button \"{p}\""))? as u32, 0, 0, 0], 0.0)),
        // the strongest wins: every alternative is a record of the same action
        Binding::Any(v) => {
            for x in v {
                records(x, scheme, action, out)?;
            }
        }
    }
    Ok(())
}

/// The binding table and the rules of an input config.
pub fn compile(input: &Input) -> Result<(Vec<BindingRecord>, RulesRecord), String> {
    let actions: Vec<&String> = input.actions.keys().collect();
    let schemes: Vec<&String> = input.schemes.keys().collect();
    let mut out = Vec::new();
    for (si, (name, binds)) in input.schemes.iter().enumerate() {
        for (action, b) in binds {
            let k = actions.iter().position(|a| *a == action).ok_or_else(|| format!("scheme {name}: no action {action}"))?;
            records(b, si as u32, k as u32, &mut out).map_err(|e| format!("scheme {name}, {action}: {e}"))?;
        }
    }
    let scheme = |n: &str| schemes.iter().position(|s| *s == n).map_or(u32::MAX, |k| k as u32);
    let mut rules = RulesRecord {
        bindings: out.len() as u32,
        join_key: key_code("Enter").unwrap(),
        leave_key: key_code("Backspace").unwrap(),
        join_pad: (pad_button("Start").unwrap() | pad_button("A").unwrap()) as u32,
        leave_pad: pad_button("Back").unwrap() as u32,
        kbm_scheme: scheme("keyboard_mouse"),
        pad_scheme: scheme("gamepad"),
        ..Default::default()
    };
    if let Some(p) = &input.players {
        rules.max = p.max.max(1);
        rules.ai_min = p.ai_min;
        rules.attract_after = p.attract_after;
        rules.kbm_scheme = scheme(&p.keyboard_scheme);
        rules.pad_scheme = scheme(&p.pad_scheme);
    }
    Ok((out, rules))
}

/// Writes `DeviceState` into the `InputDevices` singleton (change-tracked host writes).
pub struct DevicesWriter {
    h: Handle,
    f: [FieldRef; 17],
}

impl DevicesWriter {
    /// None without the input module's singleton.
    pub fn new(f: &Fabric, devices: Handle) -> Option<DevicesWriter> {
        let names = [
            "keys",
            "keys_prev",
            "mouse",
            "mouse_prev",
            "cursor",
            "wheel",
            "kbm_active",
            "connected",
            "connected_prev",
            "buttons",
            "buttons_prev",
            "left_x",
            "left_y",
            "right_x",
            "right_y",
            "lt",
            "rt",
        ];
        let v: Vec<FieldRef> = names.iter().map(|n| f.field(&format!("InputDevices.{n}"))).collect::<Option<_>>()?;
        Some(DevicesWriter { h: devices, f: v.try_into().ok()? })
    }

    pub fn write(&self, rt: &mut Runtime, s: &DeviceState) {
        let (id, f) = (self.h.id(), &self.f);
        rt.write(id, f[0], s.keys);
        rt.write(id, f[1], s.keys_prev);
        rt.write(id, f[2], s.mouse);
        rt.write(id, f[3], s.mouse_prev);
        rt.write(id, f[4], s.cursor);
        rt.write(id, f[5], s.wheel);
        rt.write(id, f[6], s.kbm_active);
        rt.write(id, f[7], s.connected);
        rt.write(id, f[8], s.connected_prev);
        rt.write(id, f[9], s.buttons);
        rt.write(id, f[10], s.buttons_prev);
        rt.write(id, f[11], s.left_x);
        rt.write(id, f[12], s.left_y);
        rt.write(id, f[13], s.right_x);
        rt.write(id, f[14], s.right_y);
        rt.write(id, f[15], s.lt);
        rt.write(id, f[16], s.rt);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bindings_flatten_and_rules_resolve_schemes() {
        let text = r#"Input(
            actions: { "fire": Button, "move": Axis2 },
            schemes: {
                "gamepad": { "move": Stick(side: "Left", deadzone: 0.2), "fire": Any([Trigger(side: "Right", threshold: 0.3), Pad("RB")]) },
                "keyboard_mouse": { "move": Keys2D(up: "W", down: "S", left: "A", right: "D"), "fire": Mouse("Left") },
            },
            players: (max: 4, ai_min: 1),
        )"#;
        let input: Input = se_schema::parse_str(None, text).unwrap();
        let (recs, rules) = compile(&input).unwrap();
        // gamepad (scheme 0): fire = trigger + RB, move = stick; keyboard_mouse (scheme 1)
        let kinds: Vec<(u32, u32, u32)> = recs.iter().map(|r| (r.scheme, r.action, r.kind)).collect();
        assert_eq!(kinds, [(0, 0, 8), (0, 0, 9), (0, 1, 7), (1, 0, 4), (1, 1, 3)]);
        assert_eq!(recs[2].param, 0.2);
        assert_eq!(recs[4].code, [0x57, 0x53, 0x41, 0x44]);
        assert_eq!((rules.bindings, rules.max, rules.ai_min, rules.kbm_scheme, rules.pad_scheme), (5, 4, 1, 1, 0));
        assert_eq!((rules.join_key, rules.leave_key, rules.join_pad, rules.leave_pad), (0x0D, 0x08, 0x1010, 0x20));
    }
}
