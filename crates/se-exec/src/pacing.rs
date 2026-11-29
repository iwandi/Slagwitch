//! Frame pacing (spec 10 §6.1): the simulation advances in fixed steps, however fast the host
//! renders. Each rendered frame adds its real time; `advance` says how many steps to run.
//!
//! ```
//! let mut pace = se_exec::pacing::FixedStep::new(60.0);
//! assert_eq!(pace.advance(1.0 / 30.0), 2); // a 30 Hz display runs two 60 Hz steps per frame
//! ```

/// Fixed-rate steps from variable real time. Time beyond `max_steps` per call is dropped, so a
/// stall (debugger, window drag) does not make the simulation race to catch up.
#[derive(Clone, Copy, Debug)]
pub struct FixedStep {
    step: f64,
    acc: f64,
    max_steps: u32,
    dropped: f64,
}

impl FixedStep {
    /// Steps at `hz` per second, at most 8 per `advance`.
    pub fn new(hz: f64) -> FixedStep {
        assert!(hz > 0.0, "step rate must be positive");
        FixedStep { step: 1.0 / hz, acc: 0.0, max_steps: 8, dropped: 0.0 }
    }

    pub fn with_max_steps(mut self, n: u32) -> FixedStep {
        self.max_steps = n.max(1);
        self
    }

    /// The step length in seconds (the `dt` for `Runtime::run_frame`).
    pub fn dt(&self) -> f32 {
        self.step as f32
    }

    /// Adds `real_dt` seconds and returns the steps to run now.
    pub fn advance(&mut self, real_dt: f64) -> u32 {
        self.acc += real_dt.max(0.0);
        // a hair of slack so that a frame of exactly n steps is not split by rounding
        let n = ((self.acc + self.step * 1e-6) / self.step).floor() as u64;
        let run = n.min(self.max_steps as u64) as u32;
        self.acc = (self.acc - run as f64 * self.step).max(0.0);
        if n > run as u64 {
            self.dropped += self.acc - self.acc % self.step;
            self.acc %= self.step;
        }
        run
    }

    /// Fraction of a step accumulated but not yet run, in [0, 1): for interpolating rendered state.
    pub fn alpha(&self) -> f32 {
        (self.acc / self.step).clamp(0.0, 1.0) as f32
    }

    /// Real time dropped by the catch-up cap so far, in seconds.
    pub fn dropped(&self) -> f64 {
        self.dropped
    }
}

#[cfg(test)]
mod tests {
    use super::FixedStep;

    #[test]
    fn game_speed_does_not_depend_on_the_display_rate() {
        for hz in [32.0, 60.0, 75.0, 144.0, 240.0] {
            let mut p = FixedStep::new(60.0);
            let steps: u32 = (0..(hz as u32 * 10)).map(|_| p.advance(1.0 / hz)).sum();
            assert!((599..=600).contains(&steps), "{hz} Hz display: {steps} steps in 10 s");
            assert!(p.alpha() < 1.0);
        }
    }

    #[test]
    fn exact_multiples_are_not_split_by_rounding() {
        let mut p = FixedStep::new(60.0);
        assert_eq!(p.advance(1.0 / 60.0), 1);
        assert_eq!(p.advance(2.0 / 60.0), 2);
        assert_eq!(p.advance(0.5 / 60.0), 0);
        assert!((p.alpha() - 0.5).abs() < 1e-4);
        assert_eq!(p.advance(0.5 / 60.0), 1);
    }

    #[test]
    fn stalls_are_capped_not_replayed() {
        let mut p = FixedStep::new(60.0).with_max_steps(4);
        assert_eq!(p.advance(1.0), 4, "a one-second stall runs four steps");
        assert!(p.alpha() < 1.0);
        assert!((p.dropped() - (1.0 - 4.0 / 60.0)).abs() < 1.0 / 60.0);
        assert_eq!(p.advance(1.0 / 60.0), 1, "then back to normal");
    }
}
