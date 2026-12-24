//! A mission's steps, shared (experiment, off by default).
//!
//! With both games running a mission as the host's character, the guest's
//! copy waits where the host's did for its player to do something: open the
//! window, take the statue. Nobody can do it there, as its player is the
//! host's stand-in. So the host's game says which action was done, and the
//! guest's tells its own script the same, through the callbacks the script
//! left on that action. The mission goes on, and plays its cutscene, in
//! both.
//!
//! The action is named by its script, spot, name and place, which the two
//! games share; their handles they don't.

use std::time::{Duration, Instant};

use larp_mod_api::menu::Ui;
use larp_mod_api::{Guid, Mod};

use coop_net::Event;

use crate::debug::{self, dlog};
use crate::feature::{Feature, Frame};
use crate::host::acts::{self, Act};

const NATIVES: &[(&str, u64)] = &[("MAKE_SPOT", acts::MAKE_SPOT), ("MAKE_SPOT_2", acts::MAKE_SPOT_2), ("ACTION_OF", acts::ACTION_OF)];

/// The same action is this near in the other game, at most.
const NEAR_M: f32 = 3.0;
/// The guest's mission may get to a step this much later than the host's.
const WAITS: Duration = Duration::from_secs(90);
const MOST_WAITING: usize = 32;

#[derive(Default)]
pub struct Steps {
    on: bool,
    /// Whether the watching began, once tried.
    watching: Option<bool>,
    /// On the guest: done by the host, not here yet.
    waiting: Vec<(Act, Instant)>,
    /// On the guest: done here by the guest, not by the host yet.
    ahead: Vec<(Act, Instant)>,
    sent: u32,
    taken: u32,
    missed: u32,
}

fn same(a: &Act, b: &Act) -> bool {
    (a.script, a.spot, a.action) == (b.script, b.spot, b.action) && a.pos.iter().zip(b.pos).all(|(p, q)| (p - q).abs() <= NEAR_M)
}

/// Takes the first action like `act` out of `from`; whether there was one.
fn take(from: &mut Vec<(Act, Instant)>, act: &Act) -> bool {
    let at = from.iter().position(|(a, _)| same(a, act));
    at.map(|i| from.remove(i)).is_some()
}

fn words(a: &Act) -> String {
    format!("{:08x} of spot {:08x} at {} (script {:#010x})", a.action, a.spot, debug::a3(a.pos), a.script)
}

impl Steps {
    fn host(&mut self, f: &Frame, done: Vec<Act>) {
        let mission = crate::missions::mission();
        for act in done {
            let ours = mission == Some(act.script);
            let sent = ours && f.session.send_step(act.script, act.spot, act.action, act.pos);
            self.sent += u32::from(sent);
            dlog!(Info, "steps", "done: {}: {}", words(&act), if sent { "told the guest" } else if ours { "not sent" } else { "not the mission's, left out" });
        }
    }

    fn guest(&mut self, done: Vec<Act>, now: Instant) {
        for act in done {
            dlog!(Info, "steps", "done here: {}", words(&act));
            if !take(&mut self.waiting, &act) {
                self.ahead.push((act, now));
            }
        }
        self.ahead.retain(|(_, t)| now.saturating_duration_since(*t) < WAITS);
        let mut i = 0;
        while let Some(&(act, since)) = self.waiting.get(i) {
            let waited = now.saturating_duration_since(since);
            let mut over = waited >= WAITS;
            if over {
                self.missed += 1;
                dlog!(Warn, "steps", "this game never came to {}: given up", words(&act));
            }
            for handle in acts::like(&act, NEAR_M) {
                if over {
                    break;
                }
                match acts::tell(handle) {
                    Ok(false) => {}
                    Ok(true) => {
                        over = true;
                        self.taken += 1;
                        dlog!(Info, "steps", "the mission here is told {} is done, {:.1} s after the host's", words(&act), waited.as_secs_f32());
                    }
                    Err(why) => {
                        over = true;
                        self.missed += 1;
                        dlog!(Warn, "steps", "telling the mission of {} failed: {why}", words(&act));
                    }
                }
            }
            if over {
                self.waiting.remove(i);
            } else {
                i += 1;
            }
        }
    }
}

impl Feature for Steps {
    fn name(&self) -> &'static str {
        "steps"
    }

    fn step(&mut self, _m: &Mod, f: &Frame) -> Option<(String, bool)> {
        if !self.on {
            return None;
        }
        let watching = *self.watching.get_or_insert_with(|| {
            let r = acts::watch();
            match &r {
                Ok(()) => dlog!(Info, "steps", "watching what the player does for the scripts"),
                Err(why) => dlog!(Warn, "steps", "cannot be done here: {why}"),
            }
            r.is_ok()
        });
        if !watching {
            return None;
        }
        for act in acts::made().iter().filter(|a| crate::missions::mission() == Some(a.script)) {
            dlog!(Debug, "steps", "the mission lets its player do {}", words(act));
        }
        let done = acts::done();
        if f.hosting {
            self.host(f, done);
        } else {
            self.guest(done, Instant::now());
        }
        None
    }

    fn on_event(&mut self, _m: &Mod, f: &Frame, e: &Event) {
        let Event::Step { script, spot, action, pos } = *e else { return };
        if !self.on || f.hosting {
            return;
        }
        let act = Act { script, spot, action, pos };
        let known = acts::like(&act, NEAR_M).len();
        if take(&mut self.ahead, &act) {
            dlog!(Info, "steps", "the host did {}: done here already", words(&act));
            return;
        }
        dlog!(Info, "steps", "the host did {}: {known} like it here", words(&act));
        if self.waiting.len() < MOST_WAITING {
            self.waiting.push((act, Instant::now()));
        }
    }

    fn menu(&mut self, ui: &mut Ui, _connected: bool) {
        ui.toggle("What the host does for a mission counts in both games", &mut self.on);
    }

    fn command(&mut self, words: &[&str]) -> Option<Result<String, String>> {
        match words {
            ["steps", w @ ("on" | "off")] => {
                self.on = *w == "on";
                Some(Ok(format!("sharing a mission's steps is {w}")))
            }
            _ => None,
        }
    }

    fn reset(&mut self, _m: &Mod, _me: Option<Guid>) {
        self.waiting.clear();
        self.ahead.clear();
    }

    fn natives(&self) -> &'static [(&'static str, u64)] {
        NATIVES
    }

    fn describe(&self) -> String {
        format!("{}, {} actions kept, {} sent, {} taken, {} missed, {} waiting", if self.on { "on" } else { "off" }, acts::kept(), self.sent, self.taken, self.missed, self.waiting.len())
    }

    fn experimental(&self) -> bool {
        true
    }

    fn kept(&self) -> Vec<(&'static str, String)> {
        vec![("steps", self.on.to_string())]
    }

    fn restore(&mut self, key: &str, value: &str) {
        if key == "steps" {
            self.on = value == "true";
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_done_in_both_games_is_done_once() {
        let act = Act { script: 1, spot: 2, action: 3, pos: [1.0, 2.0, 3.0] };
        let now = Instant::now();
        let mut ahead = vec![(act, now), (act, now)];
        assert!(!take(&mut ahead, &Act { action: 4, ..act }));
        assert!(!take(&mut ahead, &Act { pos: [9.0, 2.0, 3.0], ..act }));
        assert!(take(&mut ahead, &Act { pos: [1.2, 2.0, 3.0], ..act }));
        assert_eq!(ahead.len(), 1, "one for each time");
    }
}
