//! Guards that keep a run honest about the screen and about who is in control.
//!
//! - Observation fencing: a pointer command names the screenshot it was aimed at,
//!   and is refused if a newer one exists.
//! - Takeover: if the pointer moves between two of our actions, a person did it,
//!   and the run stops.

use crate::capture;
use crate::input;

/// How far the pointer may drift between our actions before we call it a takeover.
const DEADBAND_PX: i32 = 40;

/// True when `observation` is the newest screenshot.
pub fn is_current(observation: u64) -> bool {
    observation == capture::latest_id()
}

#[derive(Default)]
pub struct Takeover {
    after_last_action: Option<(i32, i32)>,
}

impl Takeover {
    /// Remember where the pointer ended up after one of our actions.
    pub fn mark(&mut self) {
        self.after_last_action = input::pointer();
    }

    /// True when the pointer is somewhere we did not leave it.
    pub fn happened(&self) -> bool {
        match (self.after_last_action, input::pointer()) {
            (Some(a), Some(b)) => (a.0 - b.0).abs() > DEADBAND_PX || (a.1 - b.1).abs() > DEADBAND_PX,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_newest_screenshot_is_current() {
        let id = capture::latest_id();
        assert!(is_current(id));
        assert!(!is_current(id + 1));
    }
}
