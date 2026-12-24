//! An experiment: this player's own ped steered after the partner.
//!
//! For the sections of the story that belong to the other player's
//! character, the plan is that they play in their own game and this game's
//! *player* ped goes where they go, so the mission's triggers fire on its
//! own player (see `companion.rs`, which does this for the story's AI ped).
//! Before any of that is built, one thing has to be known: **does the
//! game's player ped take orders at all?** This finds out.
//!
//! `mod coop puppet on` (or the menu): while connected, on foot and out of
//! a cutscene, this player's ped is given the same orders a stand-in gets
//! (`partner::foot_order`: go there, go there aiming, turn, jump, climb, or
//! be put there when too far), aimed [`BESIDE_M`] to the partner's side so
//! the two don't stand in one spot. This player's own controls are taken
//! away meanwhile (`DISABLE_ALL_CONTROL_ACTIONS`, every frame; `puppet
//! hands on` leaves them, to see the two fight). It ends by itself after
//! [`LONGEST`], when the partner gets in a car or is not heard from, or when
//! the game keeps putting the ped back; `puppet off` ends it at once. The
//! ped's tasks are cleared at the end, which hands it back to the player.
//!
//! What the log says, under `puppet`: each start and end with why, how far
//! the ped was from where it was sent (every [`DRIFT_EVERY`]), how many
//! orders and snaps it took, and the first answer of the controls native.
//!
//! With the bot as the partner (`coop-bot join ... --mode circle`), this
//! can be tried alone.

use std::time::{Duration, Instant};

use coop_net::{PlayerState, flags};
use larp_mod_api::menu::Ui;
use larp_mod_api::natives as n;
use larp_mod_api::{Args, Guid, Mod, Vector3};

use crate::debug::dlog;
use crate::feature::{Feature, Frame};
use crate::partner::{self, Order};
use crate::world;

/// How far to the partner's side the ped is sent (m).
const BESIDE_M: f32 = 2.0;
/// It ends by itself after this long, so a player is never left without
/// their controls.
const LONGEST: Duration = Duration::from_secs(300);
/// How often the drift is logged.
const DRIFT_EVERY: Duration = Duration::from_secs(5);
/// Snaps within [`SNAP_WINDOW`], while still [`LOSE_M`] away, before it is
/// given up: the game keeps putting the ped back (as in `companion.rs`).
const SNAPS_TO_LOSE: usize = 4;
const SNAP_WINDOW: Duration = Duration::from_secs(3);
const LOSE_M: f32 = 12.0;
/// The partner's state older than this is not followed.
const STALE: Duration = Duration::from_secs(2);

/// Where the ped is sent for a partner in state `s`: beside them, to the
/// east. Only the place changes; what they do there is theirs.
fn beside(s: &PlayerState) -> PlayerState {
    let mut to = s.clone();
    to.pos[0] += BESIDE_M;
    if let Some(aim) = to.aim.as_mut() {
        aim[0] += BESIDE_M;
    }
    to
}

/// Why the ped can't be steered now, if it can't.
fn held_back(connected: bool, in_car: bool, their_car: bool, scene: bool, stale: bool) -> Option<&'static str> {
    if !connected {
        Some("no partner")
    } else if stale {
        Some("the partner is not heard from")
    } else if scene {
        Some("a cutscene")
    } else if in_car {
        Some("you are in a car")
    } else if their_car {
        Some("the partner is in a car")
    } else {
        None
    }
}

/// The ped while it is steered.
struct Steered {
    since: Instant,
    last_order: Option<(Instant, Order)>,
    prev_flags: u16,
    airborne_until: Option<Instant>,
    weapon: u32,
    snaps: Vec<Instant>,
    drift_max: f32,
    drift_sum: f32,
    drift_n: u32,
    drift_logged: Instant,
    orders: u32,
    snapped: u32,
    /// How far the ped was from where it was sent, the frame before.
    prev_gap: f32,
    /// The game moved the ped itself: no order until then (see [`moved_by_the_game`]).
    hold_until: Option<Instant>,
}

#[derive(Default)]
pub struct Puppet {
    on: bool,
    /// Leave this player's controls alone.
    hands_on: bool,
    steered: Option<Steered>,
    /// The controls native's first answer was logged.
    controls_said: bool,
    runs: u32,
    /// The last run, for the menu and dumps.
    last: String,
}

/// How long no order is given after the game moved the ped itself.
const HOLD: Duration = Duration::from_millis(2000);
/// Closer than this the ped was "beside its spot".
const NEAR_M: f32 = 3.0;
/// Further than this a frame later, something other than walking moved it.
const JUMP_M: f32 = 6.0;

/// Whether a ped that was `before` metres from where it was sent and is
/// `now` metres from it one frame later was moved by the game (a scene
/// placing it), not left behind by its own slow walk.
fn moved_by_the_game(before: f32, now: f32) -> bool {
    before < NEAR_M && now > JUMP_M
}

impl Puppet {
    fn start(&mut self, now: Instant) {
        self.runs += 1;
        self.steered = Some(Steered {
            since: now,
            last_order: None,
            prev_flags: 0,
            airborne_until: None,
            weapon: 0,
            prev_gap: 0.0,
            hold_until: None,
            snaps: Vec::new(),
            drift_max: 0.0,
            drift_sum: 0.0,
            drift_n: 0,
            drift_logged: now,
            orders: 0,
            snapped: 0,
        });
        dlog!(Info, "puppet", "start: this player's ped follows the partner ({}controls taken away)", if self.hands_on { "no " } else { "" });
    }

    /// Hands the ped back to the player.
    fn end(&mut self, m: &Mod, me: Option<Guid>, why: &'static str) {
        let Some(t) = self.steered.take() else { return };
        self.on = false;
        if let Some(me) = me {
            world::stop(m, me);
        }
        let mean = if t.drift_n == 0 { 0.0 } else { t.drift_sum / t.drift_n as f32 };
        self.last = format!("{:.0} s, {} orders, {} snaps, {mean:.1} m from where it was sent on average: {why}", t.since.elapsed().as_secs_f32(), t.orders, t.snapped);
        dlog!(Info, "puppet", "end after {}", self.last);
        m.notify(&format!("co-op: puppet ended ({why})"), 5000);
    }

    /// Takes this player's controls away for this frame.
    fn no_controls(&mut self, m: &Mod) {
        let r = m.call(n::DISABLE_ALL_CONTROL_ACTIONS, &Args::new().int(0));
        crate::debug::native("DISABLE_ALL_CONTROL_ACTIONS", r.is_some());
        if !self.controls_said {
            self.controls_said = true;
            dlog!(Info, "puppet", "DISABLE_ALL_CONTROL_ACTIONS(0), first answer: {}", if r.is_some() { "called" } else { "could not be called" });
        }
    }

    /// One frame of steering `me` after a partner in state `s`. An error
    /// ends it.
    fn steer(&mut self, m: &Mod, me: Guid, s: &PlayerState, now: Instant) -> Result<(), &'static str> {
        let (Some(at), Some(heading)) = (world::coords(m, me), world::heading(m, me)) else {
            return Err("its position could not be read");
        };
        let Some(t) = self.steered.as_mut() else { return Ok(()) };
        let gap = world::flat_distance(at, Vector3::new(s.pos[0], s.pos[1], s.pos[2]));
        t.drift_max = t.drift_max.max(gap);
        t.drift_sum += gap;
        t.drift_n += 1;
        if now.saturating_duration_since(t.drift_logged) >= DRIFT_EVERY {
            t.drift_logged = now;
            dlog!(Info, "puppet", "drift: furthest {:.1} m from where it was sent in the last 5 s ({gap:.1} m now), {} orders, {} snaps so far", t.drift_max, t.orders, t.snapped);
            t.drift_max = 0.0;
        }
        // The weapon in their hand, if this ped has it (none is given).
        let want = if s.weapon == 0 { world::UNARMED } else { s.weapon };
        if t.weapon != want {
            t.weapon = want;
            world::equip(m, me, want, false);
        }
        let started = |flag: u16| s.has(flag) && t.prev_flags & flag == 0;
        let order = partner::foot_order(at, heading, s);
        // A ped that was beside its spot and is far from it a frame later
        // was moved by the game: a scene is starting, and the cutscene
        // flag comes a moment after. Wait for it before putting the ped back.
        let jumped = moved_by_the_game(t.prev_gap, gap);
        t.prev_gap = gap;
        if jumped && matches!(order, Order::Snap { .. }) {
            dlog!(Info, "puppet", "the game moved the ped {gap:.1} m in one frame: no order for {} ms (a scene may be starting)", HOLD.as_millis());
            t.hold_until = Some(now + HOLD);
        }
        if t.hold_until.is_some_and(|u| now < u) {
            return Ok(());
        }
        t.hold_until = None;
        let (climb, jump) = (started(flags::CLIMBING), started(flags::JUMPING));
        t.prev_flags = s.flags;
        if !matches!(order, Order::Snap { .. }) {
            if (climb && world::climb(m, me)) || (jump && world::jump(m, me)) {
                t.airborne_until = Some(now + partner::AIRBORNE);
                return Ok(());
            }
            if t.airborne_until.is_some_and(|u| now < u) {
                return Ok(());
            }
        }
        t.airborne_until = None;
        if !partner::worth_giving(t.last_order.map(|(w, o)| (now.saturating_duration_since(w), o)), order) {
            return Ok(());
        }
        t.orders += 1;
        match order {
            Order::Snap { at: to, heading } => {
                t.snapped += 1;
                t.snaps.retain(|w| now.saturating_duration_since(*w) <= SNAP_WINDOW);
                t.snaps.push(now);
                if t.snaps.len() >= SNAPS_TO_LOSE && gap > LOSE_M {
                    return Err("the game keeps putting the ped back");
                }
                dlog!(Info, "puppet", "snap: it was {gap:.1} m from where it was sent");
                world::stop(m, me);
                world::place(m, me, to, heading);
            }
            Order::Go { to, speed, heading } => {
                if world::go_to(m, me, to, speed, heading).is_none() && t.orders == 1 {
                    dlog!(Warn, "puppet", "the first go-to order could not be given");
                }
            }
            Order::Aim { to, at: aim, speed } => {
                let near = if to.z > at.z + 1.0 { 0.0 } else { 0.5 };
                world::go_aiming(m, me, to, aim, speed, near);
            }
            Order::Turn(h) => world::set_heading(m, me, h),
            Order::Hold => {}
        }
        t.last_order = Some((now, order));
        Ok(())
    }

    fn status(&self) -> String {
        match (&self.steered, self.on) {
            (Some(t), _) => format!("steering for {:.0} s, {} orders, {} snaps", t.since.elapsed().as_secs_f32(), t.orders, t.snapped),
            (None, true) => "on, waiting (needs a partner, both on foot, no cutscene)".to_owned(),
            (None, false) if self.last.is_empty() => "off".to_owned(),
            (None, false) => format!("off; last run: {}", self.last),
        }
    }
}

impl Feature for Puppet {
    fn name(&self) -> &'static str {
        "puppet"
    }

    fn step(&mut self, m: &Mod, f: &Frame) -> Option<(String, bool)> {
        if !self.on {
            self.end(m, f.me, "switched off");
            return None;
        }
        let now = Instant::now();
        let stale = f.partner.state_age.is_none_or(|a| a > STALE);
        let in_car = f.me.is_some_and(|me| world::vehicle_of(m, me).is_some());
        let their_car = f.them.is_some_and(|s| s.vehicle.is_some());
        let (Some(me), Some(them)) = (f.me, f.them) else {
            self.end(m, f.me, "no partner");
            return None;
        };
        if let Some(why) = held_back(true, in_car, their_car, f.local_scene || them.scene, stale) {
            self.end(m, Some(me), why);
            return None;
        }
        if self.steered.is_none() {
            self.start(now);
        }
        if self.steered.as_ref().is_some_and(|t| now.saturating_duration_since(t.since) >= LONGEST) {
            self.end(m, Some(me), "the longest a run goes");
            return None;
        }
        if !self.hands_on {
            self.no_controls(m);
        }
        if let Err(why) = self.steer(m, me, &beside(them), now) {
            self.end(m, Some(me), why);
            return None;
        }
        Some(("your character follows your partner (puppet test)".to_owned(), false))
    }

    fn idle(&mut self, m: &Mod, me: Option<Guid>) {
        self.end(m, me, "not connected");
    }

    fn reset(&mut self, m: &Mod, me: Option<Guid>) {
        self.end(m, me, "the session ended");
        self.on = false;
    }

    fn menu(&mut self, ui: &mut Ui, connected: bool) {
        ui.submenu("Puppet test (experimental)", |ui| {
            let mut on = self.on;
            if connected && ui.toggle("My character follows my partner", &mut on) {
                self.on = on;
            }
            ui.toggle("Leave my controls on (to see them fight)", &mut self.hands_on);
            ui.info("State", self.status());
        });
    }

    fn command(&mut self, words: &[&str]) -> Option<Result<String, String>> {
        let ["puppet", rest @ ..] = words else {
            return None;
        };
        Some(match rest {
            [] | ["status"] => Ok(self.status()),
            ["on"] => {
                self.on = true;
                Ok("puppet on: your character follows your partner, for 5 minutes at most (puppet off ends it)".into())
            }
            ["off"] => {
                self.on = false;
                Ok("puppet off".into())
            }
            ["hands", w @ ("on" | "off")] => {
                self.hands_on = *w == "on";
                Ok(format!("your own controls are {} while your character is steered", if self.hands_on { "left on" } else { "taken away" }))
            }
            _ => Err("puppet [status | on | off | hands on|off]".into()),
        })
    }

    fn natives(&self) -> &'static [(&'static str, u64)] {
        &[("DISABLE_ALL_CONTROL_ACTIONS", n::DISABLE_ALL_CONTROL_ACTIONS)]
    }

    fn describe(&self) -> String {
        format!("{} runs; {}", self.runs, self.status())
    }

    fn experimental(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ped_is_sent_beside_the_partner_not_onto_them() {
        let s = PlayerState { pos: [10.0, 20.0, 3.0], aim: Some([50.0, 20.0, 3.0]), heading: 90.0, weapon: 7, ..PlayerState::default() };
        let to = beside(&s);
        assert_eq!(to.pos, [12.0, 20.0, 3.0]);
        assert_eq!(to.aim, Some([52.0, 20.0, 3.0]));
        assert_eq!((to.heading, to.weapon), (90.0, 7));
    }

    #[test]
    fn it_only_runs_with_a_partner_on_foot_out_of_a_scene() {
        assert_eq!(held_back(true, false, false, false, false), None);
        assert_eq!(held_back(false, false, false, false, false), Some("no partner"));
        assert_eq!(held_back(true, false, false, false, true), Some("the partner is not heard from"));
        assert_eq!(held_back(true, false, false, true, false), Some("a cutscene"));
        assert_eq!(held_back(true, true, false, false, false), Some("you are in a car"));
        assert_eq!(held_back(true, false, true, false, false), Some("the partner is in a car"));
    }

    #[test]
    fn commands_are_parsed() {
        let mut p = Puppet::default();
        assert!(p.command(&["sound"]).is_none());
        assert!(p.command(&["puppet", "on"]).unwrap().is_ok());
        assert!(p.on);
        assert!(p.command(&["puppet", "hands", "on"]).unwrap().is_ok());
        assert!(p.hands_on);
        assert!(p.command(&["puppet", "off"]).unwrap().is_ok());
        assert!(!p.on);
        assert!(p.command(&["puppet", "dance"]).unwrap().is_err());
    }

    #[test]
    fn a_ped_far_from_its_spot_one_frame_after_being_beside_it_was_moved_by_the_game() {
        assert!(moved_by_the_game(0.8, 14.0));
        // Trailing a sprinting partner: far, but it was far before too.
        assert!(!moved_by_the_game(4.5, 7.0));
        // An ordinary step.
        assert!(!moved_by_the_game(0.8, 1.1));
    }
}
