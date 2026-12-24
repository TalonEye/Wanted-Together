//! Both games run a mission with the same lead (experiment, off by default).
//!
//! A mission's script asks who the player is and hands out the parts by the
//! answer: whoever plays Lucia gets her side, with the AI as Jason. With
//! each player on their own character, the two games so run two different
//! versions of the mission. Here the guest's copy of the host's mission is
//! told that the player is the host's stand-in, and that the stand-in is the
//! host's character. The script then casts the guest's own character as the
//! partner, as the host's script does.
//!
//! Only the mission's own script thread is told so (its libraries run on
//! it); the camera, phone and HUD scripts still see the real player. It is
//! decided at the script's first question, and holds until the script ends.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use coop_net::Role;
use larp_mod_api::menu::Ui;
use larp_mod_api::natives as n;
use larp_mod_api::{Args, Guid, Mod};

use crate::debug::dlog;
use crate::feature::{Feature, Frame};
use crate::host;
use crate::ownpart::{self, OwnPart};

/// Not in the catalogue. The scripts give it a character's name hash and use
/// the answer as that character's index.
pub const PERSCHAR_BY_NAME: u64 = 0xcff4_391a_eed2_20a9;

const NATIVES: &[(&str, u64)] = &[
    ("_GET_PERSCHAR_INDEX_FROM_PED_INDEX", n::_GET_PERSCHAR_INDEX_FROM_PED_INDEX),
    ("PERSCHAR_BY_NAME", PERSCHAR_BY_NAME),
    ("GET_CONTROL_NORMAL", n::GET_CONTROL_NORMAL),
    ("CLEAR_PED_TASKS", n::CLEAR_PED_TASKS),
    ("GET_SCRIPT_TASK_STATUS", n::GET_SCRIPT_TASK_STATUS),
    ("PERSCHAR_IS_HELD", crate::leadped::IS_HELD),
    ("PERSCHAR_CLAIM", crate::leadped::CLAIM),
    ("PERSCHAR_RELEASE", crate::leadped::RELEASE),
];

/// The names the scripts compare a character with.
pub fn name_hash(r: Role) -> i32 {
    match r {
        Role::Jason => 120_274_932,
        Role::Lucia => -799_506_017,
    }
}

/// The host's character's index, for the watcher; 0 when not known.
static LEAD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// How often the mission's script was told so.
static TOLD: AtomicU32 = AtomicU32::new(0);

/// Whose character a ped is: for the mission's script, the stand-in is the
/// host's.
extern "C" fn on_whose(_: u64, args: *const u64, argc: i32, ret: *const u64) {
    let lead = [LEAD[0].load(Ordering::Relaxed), LEAD[1].load(Ordering::Relaxed)];
    if lead == [0, 0] || argc < 2 || args.is_null() || ret.is_null() {
        return;
    }
    // SAFETY: the script's own cells: a ped in, an index of the same size out.
    unsafe {
        let ped = Guid { low: *args, high: *args.add(1) };
        if host::is_player_as(ped) {
            let out = ret.cast_mut();
            *out = lead[0];
            *out.add(1) = lead[1];
            TOLD.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The stand-in is left alone this long after it was last seen in a scene.
const ACTS_FOR: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct SameLead {
    on: bool,
    /// The stand-in is the game's own Jason or Lucia where it can be.
    body: bool,
    /// On the guest, from `lib.rs`: the mission the host's game runs.
    pub host_mission: Option<u32>,
    watched: Option<bool>,
    lead: Option<Role>,
    /// The mission's script takes the stand-in for the player now.
    telling: bool,
    /// The mission last planned for, and whether this game ran it already
    /// then: its script knows who the player is, and is left alone.
    planned: Option<(u32, bool)>,
    missions: u32,
    own: OwnPart,
    /// When the mission's script was last seen to have the stand-in in a
    /// scene, and whether that is logged.
    acted: Option<Instant>,
    acts: bool,
}

impl SameLead {
    /// The mission's script takes the stand-in for the player now.
    pub fn telling(&self) -> bool {
        self.telling
    }

    /// Whether this player may be moved for the host's story without being
    /// asked: a guest who turned this on.
    pub fn joins(&self, hosting: bool) -> bool {
        self.on && !hosting
    }

    /// The stand-in is to be the game's own Jason or Lucia.
    pub fn body(&self) -> bool {
        self.body
    }

    /// The mission's script has the stand-in in a scene, or on its way into
    /// one: it is left alone. Asked right before the stand-in is moved, as
    /// one order of the mod's would end the scene (2026-12-24: it never
    /// climbed in the window, and the guest's mission went no further).
    pub fn acts(&mut self, m: &Mod, stand_in: Option<Guid>) -> bool {
        if self.telling && stand_in.is_some_and(|p| ownpart::acts(m, p)) {
            self.acted = Some(Instant::now());
        }
        let acts = self.telling && self.acted.is_some_and(|t| t.elapsed() < ACTS_FOR);
        if acts != self.acts {
            self.acts = acts;
            dlog!(Info, "samelead", "the mission's script {} the stand-in in a scene", if acts { "has" } else { "no longer has" });
        }
        acts
    }

    fn off(&mut self) {
        self.own.end();
        self.acts = false;
        self.acted = None;
        host::player_as(None);
        for cell in &LEAD {
            cell.store(0, Ordering::Relaxed);
        }
        self.lead = None;
        if std::mem::take(&mut self.telling) {
            dlog!(Info, "samelead", "the mission's script is over: told {} times whose the stand-in is", TOLD.swap(0, Ordering::Relaxed));
        }
    }

    fn know(&mut self, m: &Mod, role: Role) -> bool {
        if self.lead == Some(role) {
            return true;
        }
        let watched = *self.watched.get_or_insert_with(|| host::watch_native(n::_GET_PERSCHAR_INDEX_FROM_PED_INDEX, on_whose));
        let r = m.call(PERSCHAR_BY_NAME, &Args::new().int(name_hash(role)));
        crate::debug::native("PERSCHAR_BY_NAME", r.is_some());
        let index = r.map(|r| r.guid()).filter(|g| g.is_some());
        dlog!(Info, "samelead", "{}'s character index: {index:?}; watching for whose a ped is: {watched}", role.name());
        let Some(index) = index.filter(|_| watched) else {
            dlog!(Warn, "samelead", "cannot be done here: off");
            self.on = false;
            return false;
        };
        LEAD[0].store(index.low, Ordering::Relaxed);
        LEAD[1].store(index.high, Ordering::Relaxed);
        self.lead = Some(role);
        true
    }
}

/// What the script is to be told: its hash and the ped, when all is there.
fn plan(on: bool, hosting: bool, mine: Option<Role>, theirs: Option<Role>, mission: Option<u32>, stand_in: Option<Guid>) -> Option<(u32, Guid, Role)> {
    let theirs = theirs.filter(|t| on && !hosting && mine.is_some_and(|r| r != *t))?;
    Some((mission?, stand_in?, theirs))
}

impl SameLead {
    /// Has the mission's script told who the player is, or not.
    fn tell(&mut self, m: &Mod, f: &Frame) {
        let mine = f.me_state.and_then(|s| crate::sync::role_of_model(s.model));
        let Some((script, ped, role)) = plan(self.on, f.hosting, mine, f.partner.role, self.host_mission, f.stand_in) else {
            // Told once, it is told the same to its end, though the host's
            // is over first or the stand-in is gone for a moment.
            let runs_on = self.telling && self.planned.is_some_and(|(s, _)| crate::missions::mission() == Some(s));
            if !runs_on {
                self.planned = None;
                if self.lead.is_some() {
                    self.off();
                }
            }
            return;
        };
        if self.planned.is_none_or(|(s, _)| s != script) {
            let late = crate::missions::mission() == Some(script);
            self.planned = Some((script, late));
            if late {
                dlog!(Info, "samelead", "the mission {script:#010x} runs here already: it goes on as it began");
            }
        }
        if self.planned.is_some_and(|(_, late)| late) {
            return;
        }
        if !self.know(m, role) {
            self.off();
            return;
        }
        host::player_as(Some((script, ped)));
        let telling = host::telling_script();
        if telling != self.telling {
            self.telling = telling;
            if telling {
                self.missions += 1;
                dlog!(Info, "samelead", "the mission's script {script:#010x} takes the stand-in {ped} for the player, as {}", role.name());
            }
        }
    }
}

impl Feature for SameLead {
    fn name(&self) -> &'static str {
        "samelead"
    }

    fn step(&mut self, m: &Mod, f: &Frame) -> Option<(String, bool)> {
        self.tell(m, f);
        if self.telling
            && let Some(me) = f.me
        {
            self.own.step(m, me, f.local_scene, Instant::now());
        }
        None
    }

    fn menu(&mut self, ui: &mut Ui, _connected: bool) {
        ui.toggle("Both games run a mission as the host's character", &mut self.on);
        ui.toggle("Show the other player as the game's own Jason or Lucia", &mut self.body);
    }

    fn command(&mut self, words: &[&str]) -> Option<Result<String, String>> {
        match words {
            ["samelead", w @ ("on" | "off")] => {
                self.on = *w == "on";
                Some(Ok(format!("running missions as the host's character is {w}, from the next mission on")))
            }
            ["samelead", "body", w @ ("on" | "off")] => {
                self.body = *w == "on";
                Some(Ok(format!("the game's own character as the stand-in is {w}, from the next stand-in on")))
            }
            _ => None,
        }
    }

    fn reset(&mut self, _m: &Mod, _me: Option<Guid>) {
        self.host_mission = None;
        self.planned = None;
        self.off();
    }

    fn natives(&self) -> &'static [(&'static str, u64)] {
        NATIVES
    }

    fn describe(&self) -> String {
        format!("{}, {} missions run as the host's character; {} orders left to this player, {} poses walked out of", if self.on { "on" } else { "off" }, self.missions, self.own.kept, self.own.broken)
    }

    fn experimental(&self) -> bool {
        true
    }

    fn kept(&self) -> Vec<(&'static str, String)> {
        vec![("samelead", self.on.to_string()), ("samelead_body", self.body.to_string())]
    }

    fn restore(&mut self, key: &str, value: &str) {
        match key {
            "samelead" => self.on = value == "true",
            "samelead_body" => self.body = value == "true",
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_guest_who_turned_it_on_is_moved_for_the_story() {
        let mut s = SameLead::default();
        assert!(!s.joins(false) && !s.joins(true), "off until this player turns it on");
        s.on = true;
        assert!(s.joins(false));
        assert!(!s.joins(true), "a guest cannot move the host");
    }

    #[test]
    fn only_the_guest_on_the_other_character_is_told() {
        let ped = Guid { low: 1, high: 2 };
        let (j, l) = (Some(Role::Jason), Some(Role::Lucia));
        assert_eq!(plan(true, false, l, j, Some(7), Some(ped)), Some((7, ped, Role::Jason)));
        assert_eq!(plan(true, false, j, l, Some(7), Some(ped)), Some((7, ped, Role::Lucia)));
        assert_eq!(plan(false, false, l, j, Some(7), Some(ped)), None, "off");
        assert_eq!(plan(true, true, l, j, Some(7), Some(ped)), None, "the host's script is right as it is");
        assert_eq!(plan(true, false, j, j, Some(7), Some(ped)), None, "same character");
        assert_eq!(plan(true, false, None, j, Some(7), Some(ped)), None);
        assert_eq!(plan(true, false, l, j, None, Some(ped)), None, "no mission");
        assert_eq!(plan(true, false, l, j, Some(7), None), None, "nobody to take for the player");
    }
}
