//! Players (spec 10 §3.1, §3.2): slots, sources, join-in, AI fill, and each local player's
//! `PlayerInput` written from its devices every frame (host writes, §6.1).
use crate::{Game, MAX_PLAYERS};
use se_exec::runtime::Runtime;
use se_fabric::{FieldRef, Handle};
use se_input::{ActionMap, ActionValue, Devices, PADS, Source, key_code, pad_button};
use se_schema::gameplay::ActionKind;

/// `Player.source` values.
pub const SOURCE_NONE: u32 = 0;
pub const SOURCE_LOCAL: u32 = 1;
pub const SOURCE_AI: u32 = 2;
pub const SOURCE_REMOTE: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// One player in slot 0, driven by every local device.
    Single,
    /// Up to `max` players; a device joins with Enter (keyboard) or Start / A (pad) and leaves
    /// with Backspace / Back or by disconnecting.
    LocalMulti { max: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Empty,
    Ai,
    Local(Source),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerEvent {
    Joined {
        slot: usize,
        ai: bool,
    },
    Left {
        slot: usize,
    },
    /// A slot changed between local and AI control.
    Source {
        slot: usize,
        ai: bool,
    },
}

pub struct PlayerManager {
    pub mode: Mode,
    pub map: ActionMap,
    /// Players kept by the AI while fewer humans play (1: an attract mode that plays itself).
    pub ai_min: usize,
    /// Single mode: frames without input before the AI takes over slot 0 (0: never).
    pub attract_after: u32,
    kbm: Option<usize>,
    pad: Option<usize>,
    slots: [Slot; MAX_PLAYERS],
    held: [Vec<bool>; MAX_PLAYERS],
    values: [Vec<ActionValue>; MAX_PLAYERS],
    fields: Vec<FieldRef>,
    frame_field: Option<FieldRef>,
    source_field: Option<FieldRef>,
    anchors: [Option<[f32; 2]>; MAX_PLAYERS],
    idle: u32,
    frame: u32,
}

impl PlayerManager {
    /// A manager over the project's input config; `kbm_scheme` / `pad_scheme` name the schemes
    /// keyboard-and-mouse and gamepad players use.
    pub fn new(game: &Game, rt: &Runtime, mode: Mode, kbm_scheme: &str, pad_scheme: &str) -> Result<PlayerManager, String> {
        let input = game.gameplay.input.as_ref().ok_or("no input/*.ron in the project")?;
        let map = ActionMap::new(input)?;
        let f = rt.fabric();
        let fields = map
            .actions
            .iter()
            .map(|(n, _)| f.field(&format!("PlayerInput.{n}")).ok_or_else(|| format!("no field PlayerInput.{n}")))
            .collect::<Result<Vec<_>, _>>()?;
        let n = map.actions.len();
        Ok(PlayerManager {
            mode,
            kbm: map.scheme(kbm_scheme),
            pad: map.scheme(pad_scheme),
            map,
            ai_min: 0,
            attract_after: 0,
            slots: [Slot::Empty; MAX_PLAYERS],
            held: std::array::from_fn(|_| vec![false; n]),
            values: std::array::from_fn(|_| vec![ActionValue::default(); n]),
            fields,
            frame_field: f.field("PlayerInput.frame"),
            source_field: f.field("Player.source"),
            anchors: [None; MAX_PLAYERS],
            idle: 0,
            frame: 0,
        })
    }

    pub fn slot(&self, k: usize) -> Slot {
        self.slots[k]
    }

    /// The last values evaluated for `slot` (one per action, `map.actions` order).
    pub fn values(&self, slot: usize) -> &[ActionValue] {
        &self.values[slot]
    }

    /// Screen position (NDC) of the slot's anchor for `CursorFrom` bindings, e.g. its pawn.
    pub fn set_anchor(&mut self, slot: usize, ndc: Option<[f32; 2]>) {
        self.anchors[slot] = ndc;
    }

    fn humans(&self) -> usize {
        self.slots.iter().filter(|s| matches!(s, Slot::Local(_))).count()
    }

    fn assigned(&self, src: Source) -> bool {
        self.slots.contains(&Slot::Local(src))
    }

    fn set_source(&mut self, rt: &mut Runtime, h: Handle, source: u32) {
        if let Some(fr) = self.source_field {
            rt.write(h.id(), fr, source);
        }
    }

    /// Takes `slot` for `slot_state` (joining the player if the slot was empty).
    fn occupy(&mut self, game: &mut Game, rt: &mut Runtime, slot: usize, state: Slot, events: &mut Vec<PlayerEvent>) -> Result<(), String> {
        let ai = state == Slot::Ai;
        let source = if ai { SOURCE_AI } else { SOURCE_LOCAL };
        match self.slots[slot] {
            Slot::Empty => {
                game.join(rt, slot, source)?;
                events.push(PlayerEvent::Joined { slot, ai });
            }
            _ => {
                if let Some(h) = game.player(slot) {
                    self.set_source(rt, h, source);
                }
                events.push(PlayerEvent::Source { slot, ai });
            }
        }
        self.slots[slot] = state;
        self.held[slot].iter_mut().for_each(|h| *h = false);
        Ok(())
    }

    fn release(&mut self, game: &mut Game, rt: &mut Runtime, slot: usize, events: &mut Vec<PlayerEvent>) -> Result<(), String> {
        game.leave(rt, slot)?;
        self.slots[slot] = Slot::Empty;
        events.push(PlayerEvent::Left { slot });
        Ok(())
    }

    /// Once per frame, before `run_frame`: joins and leaves, AI fill, and the local players'
    /// `PlayerInput`. Returns what changed.
    pub fn update(&mut self, game: &mut Game, rt: &mut Runtime, d: &Devices) -> Result<Vec<PlayerEvent>, String> {
        let mut events = Vec::new();
        self.frame = self.frame.wrapping_add(1);
        let active = d.kbm_active || (0..PADS).any(|k| d.pads[k].connected && (d.pads[k].buttons != 0 || stick_moved(d, k)));
        match self.mode {
            Mode::Single => {
                self.idle = if active { 0 } else { self.idle.saturating_add(1) };
                let ai = self.ai_min > 0 && self.attract_after > 0 && self.idle >= self.attract_after;
                let want = if ai { Slot::Ai } else { Slot::Local(Source::All) };
                if self.slots[0] != want {
                    self.occupy(game, rt, 0, want, &mut events)?;
                }
            }
            Mode::LocalMulti { max } => {
                let max = max.min(MAX_PLAYERS);
                // leaving: Backspace / Back, or a pad that disconnected
                for s in 0..max {
                    if let Slot::Local(src) = self.slots[s] {
                        let leave = match src {
                            Source::KeyboardMouse => d.key_pressed(key_code("Backspace").unwrap()),
                            Source::Pad(k) => d.pad_pressed(k, pad_button("Back").unwrap()) || !d.pads[k].connected,
                            Source::All => false,
                        };
                        if leave {
                            self.release(game, rt, s, &mut events)?;
                        }
                    }
                }
                // joining: Enter, or Start / A on an unassigned pad; an AI slot is taken over
                let mut joins = Vec::new();
                if d.key_pressed(key_code("Enter").unwrap()) && !self.assigned(Source::KeyboardMouse) {
                    joins.push(Source::KeyboardMouse);
                }
                for k in 0..PADS {
                    let start = pad_button("Start").unwrap() | pad_button("A").unwrap();
                    if d.pads[k].connected && d.pad_pressed(k, start) && !self.assigned(Source::Pad(k)) {
                        joins.push(Source::Pad(k));
                    }
                }
                for src in joins {
                    // an AI-controlled slot is taken over first: its player stays, only the source changes
                    let free = (0..max).find(|&s| self.slots[s] == Slot::Ai).or_else(|| (0..max).find(|&s| self.slots[s] == Slot::Empty));
                    if let Some(s) = free {
                        self.occupy(game, rt, s, Slot::Local(src), &mut events)?;
                    }
                }
                // AI fill: keep ai_min players while fewer humans play
                let want = self.ai_min.saturating_sub(self.humans()).min(max);
                let mut ais = self.slots.iter().filter(|s| **s == Slot::Ai).count();
                while ais > want {
                    let s = (0..max).rev().find(|&s| self.slots[s] == Slot::Ai).unwrap();
                    self.release(game, rt, s, &mut events)?;
                    ais -= 1;
                }
                while ais < want {
                    let Some(s) = (0..max).find(|&s| self.slots[s] == Slot::Empty) else { break };
                    self.occupy(game, rt, s, Slot::Ai, &mut events)?;
                    ais += 1;
                }
            }
        }
        self.write_inputs(game, rt, d);
        Ok(events)
    }

    /// Evaluates and writes `PlayerInput` of every local slot.
    fn write_inputs(&mut self, game: &Game, rt: &mut Runtime, d: &Devices) {
        for s in 0..MAX_PLAYERS {
            let Slot::Local(src) = self.slots[s] else { continue };
            let Some(h) = game.player(s) else { continue };
            let schemes: [usize; 2];
            let list: &[usize] = match (src, self.kbm, self.pad) {
                (Source::KeyboardMouse, Some(k), _) => {
                    schemes = [k, k];
                    &schemes[..1]
                }
                (Source::Pad(_), _, Some(p)) => {
                    schemes = [p, p];
                    &schemes[..1]
                }
                (Source::All, Some(k), Some(p)) => {
                    schemes = [k, p];
                    &schemes[..]
                }
                (Source::All, Some(k), None) | (Source::All, None, Some(k)) => {
                    schemes = [k, k];
                    &schemes[..1]
                }
                _ => &[],
            };
            self.map.eval(d, src, list, self.anchors[s], &mut self.held[s], &mut self.values[s]);
            for (k, v) in self.values[s].iter().enumerate() {
                let fr = self.fields[k];
                match v.kind {
                    Some(ActionKind::Button) => rt.write(h.id(), fr, v.bits),
                    Some(ActionKind::Axis1) => rt.write(h.id(), fr, v.axis[0]),
                    Some(ActionKind::Axis2) => rt.write(h.id(), fr, v.axis),
                    None => false,
                };
            }
            if let Some(fr) = self.frame_field {
                rt.write(h.id(), fr, self.frame);
            }
        }
    }
}

fn stick_moved(d: &Devices, k: usize) -> bool {
    let p = &d.pads[k];
    p.left.iter().chain(&p.right).any(|v| v.abs() > 0.3) || p.lt > 0.3 || p.rt > 0.3
}
