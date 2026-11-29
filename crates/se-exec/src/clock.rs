//! Clocks (spec 09 §3): time is not one source. Each clock scales its parent's time step; jobs
//! see their phase's clock in `Frame.dt` and every clock in `Frame.clock_dt`.
//!
//! Built-in hierarchy: `real` (the host's time step) -> `game` -> `world`, and `real` -> `ui`.
//! Projects add clocks under any of them (pipeline.ron `clocks`), up to [`MAX_CLOCKS`].

/// Clocks per runtime (the `Frame` uniform carries one slot per clock).
pub const MAX_CLOCKS: usize = 16;
pub const CLOCK_REAL: u8 = 0;
pub const CLOCK_GAME: u8 = 1;
pub const CLOCK_WORLD: u8 = 2;
pub const CLOCK_UI: u8 = 3;

const BUILT_IN: [(&str, u8); 4] = [("real", CLOCK_REAL), ("game", CLOCK_REAL), ("world", CLOCK_GAME), ("ui", CLOCK_REAL)];

/// The clock hierarchy and its state. Parents always have lower ids than their children, so one
/// pass in id order propagates a frame's time step.
#[derive(Clone, Debug)]
pub struct Clocks {
    names: Vec<String>,
    parent: Vec<u8>,
    scale: Vec<f32>,
    paused: Vec<bool>,
    dt: [f32; MAX_CLOCKS],
    time: [f64; MAX_CLOCKS],
}

impl Default for Clocks {
    fn default() -> Self {
        Clocks::new(&[]).unwrap()
    }
}

impl Clocks {
    /// The built-in clocks plus `extra` (name, parent name), each parent defined before its child.
    pub fn new(extra: &[(String, String)]) -> Result<Clocks, String> {
        let mut c = Clocks {
            names: Vec::new(),
            parent: Vec::new(),
            scale: Vec::new(),
            paused: Vec::new(),
            dt: [0.0; MAX_CLOCKS],
            time: [0.0; MAX_CLOCKS],
        };
        for (name, parent) in BUILT_IN {
            c.push(name, parent);
        }
        for (name, parent) in extra {
            if c.id(name).is_some() {
                return Err(format!("clock \"{name}\" is defined twice"));
            }
            let p = c.id(parent).ok_or_else(|| format!("clock \"{name}\": unknown parent \"{parent}\" (define parents first)"))?;
            if c.names.len() == MAX_CLOCKS {
                return Err(format!("clock \"{name}\": at most {MAX_CLOCKS} clocks"));
            }
            c.push(name, p);
        }
        Ok(c)
    }

    fn push(&mut self, name: &str, parent: u8) {
        self.names.push(name.to_string());
        self.parent.push(parent);
        self.scale.push(1.0);
        self.paused.push(false);
    }

    pub fn id(&self, name: &str) -> Option<u8> {
        self.names.iter().position(|n| n == name).map(|i| i as u8)
    }

    pub fn name(&self, id: u8) -> &str {
        &self.names[id as usize]
    }

    pub fn count(&self) -> usize {
        self.names.len()
    }

    pub fn parent(&self, id: u8) -> Option<u8> {
        (id != CLOCK_REAL).then(|| self.parent[id as usize])
    }

    /// Time scale against the parent (1: same speed, 0.25: bullet time). Not for `real`.
    pub fn set_scale(&mut self, id: u8, scale: f32) {
        assert!(id != CLOCK_REAL, "the real clock follows the host");
        assert!(scale >= 0.0 && scale.is_finite(), "clock scales are finite and not negative");
        self.scale[id as usize] = scale;
    }

    pub fn scale(&self, id: u8) -> f32 {
        self.scale[id as usize]
    }

    /// A paused clock (and every clock under it) does not advance; phases bound to it are skipped.
    pub fn set_paused(&mut self, id: u8, paused: bool) {
        assert!(id != CLOCK_REAL, "the real clock follows the host");
        self.paused[id as usize] = paused;
    }

    pub fn paused(&self, id: u8) -> bool {
        self.paused[id as usize]
    }

    /// This frame's time step of the clock.
    pub fn dt(&self, id: u8) -> f32 {
        self.dt[id as usize]
    }

    /// Time the clock has advanced since the runtime started.
    pub fn time(&self, id: u8) -> f64 {
        self.time[id as usize]
    }

    /// Starts a frame of `real_dt` seconds: every clock's time step is its parent's times its
    /// scale (0 while it or an ancestor is paused).
    pub fn advance(&mut self, real_dt: f32) {
        self.dt[0] = real_dt;
        for i in 1..self.names.len() {
            let p = self.parent[i] as usize;
            self.dt[i] = if self.paused[i] { 0.0 } else { self.dt[p] * self.scale[i] };
        }
        for i in 0..self.names.len() {
            self.time[i] += self.dt[i] as f64;
        }
    }

    /// Time steps and times of every clock, for the `Frame` uniform.
    pub(crate) fn table(&self) -> ([f32; MAX_CLOCKS], [f32; MAX_CLOCKS]) {
        (self.dt, self.time.map(|t| t as f32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks_scale_and_pause_down_the_hierarchy() {
        let mut c = Clocks::new(&[("player".into(), "game".into()), ("cutscene".into(), "world".into())]).unwrap();
        let (player, cutscene) = (c.id("player").unwrap(), c.id("cutscene").unwrap());
        assert_eq!((player, cutscene), (4, 5));
        c.advance(0.1);
        for id in 0..6 {
            assert_eq!(c.dt(id), 0.1, "{}", c.name(id));
        }
        // bullet time: the world at a quarter, the player at full speed, the UI untouched
        c.set_scale(CLOCK_WORLD, 0.25);
        c.advance(0.1);
        assert_eq!((c.dt(CLOCK_WORLD), c.dt(cutscene), c.dt(player), c.dt(CLOCK_UI)), (0.025, 0.025, 0.1, 0.1));
        // pausing the game stops everything under it but not the UI
        c.set_paused(CLOCK_GAME, true);
        c.advance(0.1);
        assert_eq!((c.dt(CLOCK_GAME), c.dt(CLOCK_WORLD), c.dt(player), c.dt(CLOCK_UI), c.dt(CLOCK_REAL)), (0.0, 0.0, 0.0, 0.1, 0.1));
        assert!((c.time(CLOCK_WORLD) - 0.125).abs() < 1e-6 && (c.time(CLOCK_UI) - 0.3).abs() < 1e-6);
    }

    #[test]
    fn clock_definitions_are_checked() {
        assert!(Clocks::new(&[("game".into(), "real".into())]).unwrap_err().contains("defined twice"));
        assert!(Clocks::new(&[("a".into(), "b".into()), ("b".into(), "real".into())]).unwrap_err().contains("define parents first"));
        let many: Vec<(String, String)> = (0..13).map(|k| (format!("c{k}"), "game".to_string())).collect();
        assert!(Clocks::new(&many).unwrap_err().contains("at most 16"));
    }
}
