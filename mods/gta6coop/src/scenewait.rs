//! Neither player goes on from a mission's cutscene until both are out of it.
//!
//! Each game plays its own cutscene, and one ends before the other (8.7 s
//! apart in the first real mission). The player who is out first has their
//! game slowed to a crawl, its mission script, enemies and timers with it,
//! until the other is out too. Only a player who is out of the cutscene is
//! ever held, so the two games cannot wait for each other.
//!
//! It crawls rather than stops: 0.05 is the slowest speed the game's own
//! scripts set, and a game timer standing still reads as the pause menu
//! (see `story.rs`).

use std::time::{Duration, Instant};

use larp_mod_api::menu::Ui;
use larp_mod_api::natives as n;
use larp_mod_api::{Args, Guid, Mod};

use crate::debug::dlog;
use crate::feature::{Feature, Frame};

const NATIVES: &[(&str, u64)] = &[("SET_TIME_SCALE", n::SET_TIME_SCALE)];

/// The game's speed while it waits.
const CRAWL: f32 = 0.05;
/// A scene counts as over, on either side, once it has been for this long:
/// the camera is away for a moment between a scene's shots.
const SETTLED: Duration = Duration::from_millis(300);
/// The longest wait, should the other game be stuck in its scene.
const LONGEST: Duration = Duration::from_secs(120);
/// The partner saying nothing for this long is not waited for.
const SILENT: Duration = Duration::from_secs(3);

/// What one frame tells.
#[derive(Clone, Copy, Debug)]
struct Now {
    at: Instant,
    mine: bool,
    theirs: bool,
    mission: bool,
    heard: bool,
    go_on: bool,
}

/// When to wait, with no game in it.
#[derive(Debug, Default)]
struct Wait {
    /// Both were in a cutscene at once, and this player's is not over yet.
    shared: bool,
    /// Each was seen out of a cutscene. The pose the game loads into, until
    /// a key is pressed, reads as one: it is not waited for.
    mine_been_out: bool,
    theirs_been_out: bool,
    mine_seen: Option<Instant>,
    theirs_seen: Option<Instant>,
    since: Option<Instant>,
}

impl Wait {
    /// Moves on a frame. When a wait ends, why.
    fn step(&mut self, mut n: Now) -> Option<&'static str> {
        self.mine_been_out |= !n.mine;
        self.theirs_been_out |= n.heard && !n.theirs;
        n.mine &= self.mine_been_out;
        n.theirs &= self.theirs_been_out;
        if n.mine {
            self.mine_seen = Some(n.at);
        }
        if n.theirs {
            self.theirs_seen = Some(n.at);
        }
        let over = |seen: Option<Instant>| seen.is_none_or(|t| n.at.saturating_duration_since(t) >= SETTLED);
        if let Some(since) = self.since {
            let why = if n.mine {
                "this player is in a cutscene again"
            } else if !n.heard {
                "nothing is heard from the other player"
            } else if over(self.theirs_seen) {
                "both are out of the cutscene"
            } else if n.go_on {
                "this player chose to go on"
            } else if n.at.saturating_duration_since(since) >= LONGEST {
                "it took too long"
            } else {
                return None;
            };
            self.since = None;
            return Some(why);
        }
        if n.mine && n.theirs && n.mission && n.heard {
            self.shared = true;
        } else if self.shared && over(self.mine_seen) {
            self.shared = false;
            if n.heard && !over(self.theirs_seen) {
                self.since = Some(n.at);
            }
        }
        None
    }
}

pub struct SceneWait {
    on: bool,
    wait: Wait,
    /// The game's speed is the mod's now.
    slowed: bool,
    waits: u32,
    longest: Duration,
}

impl Default for SceneWait {
    fn default() -> Self {
        SceneWait { on: true, wait: Wait::default(), slowed: false, waits: 0, longest: Duration::ZERO }
    }
}

fn set_speed(m: &Mod, speed: f32) -> bool {
    let done = m.call(n::SET_TIME_SCALE, &Args::new().float(speed)).is_some();
    crate::debug::native("SET_TIME_SCALE", done);
    done
}

impl SceneWait {
    fn let_go(&mut self, m: &Mod) {
        if self.slowed {
            self.slowed = false;
            set_speed(m, 1.0);
        }
    }
}

impl Feature for SceneWait {
    fn name(&self) -> &'static str {
        "scenewait"
    }

    fn step(&mut self, m: &Mod, f: &Frame) -> Option<(String, bool)> {
        if !self.on {
            self.wait = Wait::default();
            self.let_go(m);
            return None;
        }
        let at = Instant::now();
        let since = self.wait.since;
        let ended = self.wait.step(Now {
            at,
            mine: f.local_scene,
            theirs: f.them.is_some_and(|s| s.scene),
            mission: crate::missions::in_mission(),
            heard: f.partner.state_age.is_some_and(|a| a < SILENT),
            go_on: f.interact,
        });
        if let Some(why) = ended {
            let took = since.map_or(Duration::ZERO, |t| at.saturating_duration_since(t));
            self.longest = self.longest.max(took);
            dlog!(Info, "scenewait", "going on after {:.1} s: {why}", took.as_secs_f32());
            self.let_go(m);
        }
        let start = self.wait.since?;
        if since.is_none() {
            self.waits += 1;
            dlog!(Info, "scenewait", "out of the cutscene before {}: waiting for them", f.partner.name);
        }
        // Every frame: the mission's script may set the speed too.
        self.slowed |= set_speed(m, CRAWL);
        let key = crate::key_name(f.settings.interact_key);
        let left = LONGEST.saturating_sub(at.saturating_duration_since(start)).as_secs();
        Some((format!("Waiting for {}'s cutscene to end ({left} s at most): press {key} to go on", f.partner.name), false))
    }

    fn menu(&mut self, ui: &mut Ui, _connected: bool) {
        ui.toggle("Wait for each other after cutscenes", &mut self.on);
    }

    fn command(&mut self, words: &[&str]) -> Option<Result<String, String>> {
        match words {
            ["scenewait", w @ ("on" | "off")] => {
                self.on = *w == "on";
                Some(Ok(format!("waiting for each other after cutscenes is {w}")))
            }
            _ => None,
        }
    }

    fn reset(&mut self, m: &Mod, _me: Option<Guid>) {
        self.wait = Wait::default();
        self.let_go(m);
    }

    fn natives(&self) -> &'static [(&'static str, u64)] {
        NATIVES
    }

    fn describe(&self) -> String {
        format!("{}, waited {} times, {:.1} s at the longest", if self.on { "on" } else { "off" }, self.waits, self.longest.as_secs_f32())
    }

    fn kept(&self) -> Vec<(&'static str, String)> {
        vec![("scenewait", self.on.to_string())]
    }

    fn restore(&mut self, key: &str, value: &str) {
        if key == "scenewait" {
            self.on = value != "false";
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays `(ms, mine, theirs)` frames in a mission and gives whether it
    /// waits after each.
    fn play(w: &mut Wait, t0: Instant, frames: &[(u64, bool, bool)]) -> Vec<bool> {
        frames
            .iter()
            .map(|&(ms, mine, theirs)| {
                w.step(Now { at: t0 + Duration::from_millis(ms), mine, theirs, mission: true, heard: true, go_on: false });
                w.since.is_some()
            })
            .collect()
    }

    /// Both have been out of a cutscene before.
    fn in_the_world() -> Wait {
        Wait { mine_been_out: true, theirs_been_out: true, ..Wait::default() }
    }

    #[test]
    fn the_pose_the_game_loads_into_is_not_waited_for() {
        let mut w = Wait::default();
        let t = Instant::now();
        assert_eq!(play(&mut w, t, &[(0, true, true), (5000, false, true), (45_000, false, true), (46_000, false, false)]), [false; 4]);
        assert_eq!(play(&mut w, t, &[(60_000, true, true), (70_000, false, true)]), [false, true], "a real one after it is");
    }

    #[test]
    fn the_first_one_out_waits_for_the_other() {
        let mut w = in_the_world();
        let got = play(&mut w, Instant::now(), &[(0, true, true), (100, false, true), (400, false, true), (9000, false, true), (9100, false, false), (9400, false, false)]);
        assert_eq!(got, [false, false, true, true, true, false]);
    }

    #[test]
    fn the_last_one_out_does_not_wait() {
        let mut w = in_the_world();
        let got = play(&mut w, Instant::now(), &[(0, true, true), (5000, true, false), (9000, false, false), (9400, false, false)]);
        assert_eq!(got, [false; 4]);
    }

    #[test]
    fn a_cut_between_shots_is_not_the_end() {
        let mut w = in_the_world();
        let got = play(&mut w, Instant::now(), &[(0, true, true), (50, false, true), (100, true, true), (350, false, true)]);
        assert_eq!(got, [false; 4]);
    }

    #[test]
    fn only_a_mission_scene_both_were_in_is_waited_for() {
        let mut w = in_the_world();
        assert_eq!(play(&mut w, Instant::now(), &[(0, true, false), (1000, false, true), (2000, false, true)]), [false; 3]);
        let t = Instant::now();
        let free = |ms, mine| Now { at: t + Duration::from_millis(ms), mine, theirs: true, mission: false, heard: true, go_on: false };
        let mut w = in_the_world();
        w.step(free(0, true));
        w.step(free(1000, false));
        assert!(w.since.is_none());
    }

    #[test]
    fn a_wait_always_has_a_way_out() {
        let t = Instant::now();
        let held = || {
            let mut w = in_the_world();
            assert!(play(&mut w, t, &[(0, true, true), (400, false, true)])[1]);
            w
        };
        let at = |ms| Now { at: t + Duration::from_millis(ms), mine: false, theirs: true, mission: true, heard: true, go_on: false };
        assert!(held().step(Now { go_on: true, ..at(500) }).is_some());
        assert!(held().step(Now { heard: false, ..at(500) }).is_some());
        assert!(held().step(Now { mine: true, ..at(500) }).is_some());
        assert!(held().step(at(119_000)).is_none());
        assert!(held().step(at(121_000)).is_some());
    }
}
