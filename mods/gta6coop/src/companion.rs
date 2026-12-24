//! The guest takes over the story's own ped of their character, on the
//! host's game (step 4 of the plan, an experiment).
//!
//! When a mission has both leads, the host's game makes the other one as
//! an AI ped (Lucia for a Jason host). The mission waits for *that* ped:
//! "Lucia reached the door", "Lucia is in the car". A stand-in made by the
//! mod can't set those off. So on the host, this finds that ped and, once
//! the guest walks up to it, steers it from the guest's movement in place
//! of the stand-in, which is hidden meanwhile. The mission's own triggers
//! may then fire, since its own ped is the one moving.
//!
//! Modes (`mod coop companion off|watch|drive`, or the menu):
//! - **watch** (the default): finds the ped and logs what it can about it,
//!   steering nothing. Safe.
//! - **drive**: takes the ped over while the guest is within [`TAKE_M`] of
//!   it, on foot, with nobody in a cutscene, and lets go when any of that
//!   stops being true, or the ped goes. Each take-over and let-go marks the
//!   moment in both logs (with a dump), so a test can be read afterwards.
//! - **always** (an experiment on top of drive): in a mission the ped is
//!   the guest's from the moment it is found. The stand-in is not shown
//!   while the ped is there, and a guest who is not beside it is asked to
//!   come to it ([`Ask::BringYou`], as "bring my partner here" does; again
//!   every [`ASK_EVERY`] until they are). So after a cutscene that makes
//!   the ped anew somewhere else, the guest goes to it, not it to them.
//! - **off**.
//!
//! - A walk a mission gives the ped, alone or at the start of a sequence,
//!   is the guest's to do in **always** ([`crate::orders`]): they are shown
//!   the spot, and the ped is given the script's own order back once they
//!   are there, or are plainly not going. Anything else is the ped's own;
//!   the guest has it back when it waits again, or when they walk out of a
//!   pose it is only holding.
//!
//! What it does not do yet: cars (it lets go when the guest gets in one),
//! shots (the ped raises its weapon where they aim; the guest's own game
//! still decides what their shots hit), and anything on the guest's
//! screen beyond the copy of the host's street, which leaves this ped out
//! while it is taken over.
//!
//! Unknowns, each logged: whether the ped is found by its model near the
//! host (`GET_PED_NEARBY_PEDS`, tested), whether the mission's own tasks
//! fight the go-to orders (the log says how far the ped drifts from the
//! guest), and what the `PERSCHAR` natives say about it
//! (`mod coop companion probe`, IDA-only natives: may crash the game).
//!
//! The `PERSCHAR` lookup (`companion_perschar` in `settings.txt`, Settings
//! menu; off by default). With **log**, each ped found by its model is
//! asked, one IDA-only native at a time and only while the answers make
//! sense, what the persistent-character natives say about it:
//! ped -> index (`_GET_PERSCHAR_INDEX_FROM_PED_INDEX`), is the index valid
//! (`_IS_PERSISTENT_CHARACTER_VALID`), index -> ped
//! (`_GET_PERSCHAR_PED_INDEX`, compared with the found ped), its model
//! (`_GET_PERSCHAR_MODEL_NAME`) and whether it is dead
//! (`_IS_PERSISTENT_CHARACTER_DEAD`). Before each call the log says which
//! native comes next and is flushed, so a crash leaves its name as the last
//! line. A nonsense answer switches the lookup off for the game run. With
//! **use**, an index that gave the found ped back (kept in `companion.txt`)
//! is asked for the ped first, on this and later runs, before the search by
//! model; a ped it gives that isn't the right model is not taken.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use coop_net::{Ask, PlayerState, StoryPed, flags};
use larp_mod_api::menu::Ui;
use larp_mod_api::natives as n;
use larp_mod_api::store::Store;
use larp_mod_api::{Args, Guid, Mod, Result4, Vector3};

use crate::debug::{self, dlog};
use crate::feature::{Feature, Frame};
use crate::orders::{self, Kind, NavSettings, Order};
use crate::partner::{self, Order as Step};
use crate::world;

/// How often the ped is looked for, while it isn't known.
const SEARCH_EVERY: Duration = Duration::from_secs(1);
/// The guest takes the ped over within this of it.
pub const TAKE_M: f32 = 4.0;
/// The ped is let go when, after a snap, it is still this far from the
/// guest (the mission holds it somewhere).
const LOSE_M: f32 = 12.0;
/// Snaps in a row, each within this of the last, before it is let go
/// (the mission keeps putting it back).
const SNAPS_TO_LOSE: u32 = 4;
const SNAP_WINDOW: Duration = Duration::from_secs(3);
/// After a let-go, no take-over for this long (no flapping at the edge).
const RETAKE_AFTER: Duration = Duration::from_secs(4);
/// The same after the story had something for it to do.
const RETAKE_AFTER_STORY: Duration = Duration::from_secs(1);
/// How often a ped the story has is asked whether it is waiting again.
const WAITS_EVERY: Duration = Duration::from_millis(100);
/// A ped that has held a pose for this long (scripts have it lean on
/// something for as long as they wait for the player) is the player's again
/// once they move.
const POSE_FOR: Duration = Duration::from_secs(3);
/// Moving, to get out of a pose, is at least this fast.
const MOVES_MPS: f32 = 1.0;
/// How often the model to look for, and whether the found ped is still
/// there, are checked (each is several natives).
const CHECK_EVERY: Duration = Duration::from_millis(500);

const MODES: [&str; 4] = ["Off", "Watch (find it, steer nothing)", "Take over (drive)", "Always them (in a mission, bring them to it)"];
/// In always mode, how often a guest who is not beside the ped is asked to
/// come to it (their prompt lasts 15 s).
const ASK_EVERY: Duration = Duration::from_secs(20);

const NATIVES: &[(&str, u64)] = &[
    (
        "_GET_PERSCHAR_INDEX_FROM_PED_INDEX",
        n::_GET_PERSCHAR_INDEX_FROM_PED_INDEX,
    ),
    ("_IS_PERSISTENT_CHARACTER_VALID", n::_IS_PERSISTENT_CHARACTER_VALID),
    ("_GET_PERSCHAR_PED_INDEX", n::_GET_PERSCHAR_PED_INDEX),
    ("_GET_PERSCHAR_MODEL_NAME", n::_GET_PERSCHAR_MODEL_NAME),
    ("_IS_PERSISTENT_CHARACTER_DEAD", n::_IS_PERSISTENT_CHARACTER_DEAD),
];

/// A ped found by its model is asked about at most this often.
const PERSCHAR_EVERY: Duration = Duration::from_secs(30);
/// The most rounds of `PERSCHAR` questions in one game run.
const PERSCHAR_ROUNDS: u32 = 20;
/// The kept index is asked for the ped at most this often (`use`).
const USE_EVERY: Duration = Duration::from_secs(10);
/// The file the index that gave the found ped back is kept in.
const PERSCHAR_STORE: &str = "companion";

/// `companion_perschar` in `settings.txt`: what the IDA-only `PERSCHAR`
/// natives are used for. Off by default: wrong arguments can crash the game.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Perschar {
    #[default]
    Off,
    /// Ask them about each ped found by its model, and log the answers.
    Log,
    /// As `Log`, and look the ped up by its index (once one gave it back)
    /// before searching by model.
    Use,
}

impl Perschar {
    pub const ALL: [Perschar; 3] = [Perschar::Off, Perschar::Log, Perschar::Use];
    pub const LABELS: [&'static str; 3] = ["Off", "Log (IDA-only, save first)", "Use (IDA-only, save first)"];

    pub fn word(self) -> &'static str {
        match self {
            Perschar::Off => "off",
            Perschar::Log => "log",
            Perschar::Use => "use",
        }
    }

    pub fn parse(s: &str) -> Option<Perschar> {
        Perschar::ALL.into_iter().find(|p| p.word().eq_ignore_ascii_case(s.trim()))
    }
}

/// A native's bool answer, when it looks like one (the low 32 bits 0 or 1).
fn sane_bool(raw: u64) -> Option<bool> {
    match raw as u32 {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// A 16-byte answer (an `Entity` or `Ped` in the catalogue): `Ok(None)` for
/// all zero (no such thing), `Err` when the native could not be called.
fn judge_handle(name: &str, r: Option<Result4>) -> Result<Option<Guid>, String> {
    let r = r.ok_or_else(|| format!("{name} could not be called"))?;
    let g = r.guid();
    Ok(g.is_some().then_some(g))
}

/// A bool answer: `Err` when it could not be called or isn't 0 or 1.
fn judge_bool(name: &str, r: Option<Result4>) -> Result<bool, String> {
    let r = r.ok_or_else(|| format!("{name} could not be called"))?;
    sane_bool(r.0[0]).ok_or_else(|| format!("{name} gave {:#x}, not a bool", r.0[0]))
}

/// Whether `_GET_PERSCHAR_MODEL_NAME`'s raw answer is `model`: the whole
/// slot, or its low 32 bits (a joaat hash). Its return type is `Any`, so it
/// may also be a pointer to a name: it is never read as one.
fn model_matches(raw: u64, model: u64) -> bool {
    raw == model || (raw as u32 != 0 && raw as u32 == model as u32)
}

/// A persistent-character index as `companion.txt` keeps it.
fn handle_text(g: Guid) -> String {
    format!("{:016x}:{:016x}", g.high, g.low)
}

fn parse_handle(s: &str) -> Option<Guid> {
    let (high, low) = s.trim().split_once(':')?;
    let g = Guid { high: u64::from_str_radix(high, 16).ok()?, low: u64::from_str_radix(low, 16).ok()? };
    g.is_some().then_some(g)
}

/// The `PERSCHAR` questions: what has been asked and learned this run.
#[derive(Default)]
struct PerscharProbe {
    /// Why it is off for the game run, once it is.
    off: Option<String>,
    /// The ped last asked about, and when.
    ped: Option<Guid>,
    last: Option<Instant>,
    rounds: u32,
    /// The natives whose first answer has been logged (by bit).
    told: u8,
    /// Indexes that gave the found ped back, by model (also in the file).
    known: BTreeMap<u64, Guid>,
    loaded: bool,
    /// Rounds in which index -> ped gave the found ped back, or another.
    same: u32,
    other: u32,
    /// Peds found by their index (`use`), and lookups that gave none.
    used: u32,
    use_missed: u32,
    told_use: bool,
    /// When the kept index was last asked for the ped.
    use_last: Option<Instant>,
}

impl PerscharProbe {
    fn load(&mut self, m: &Mod) {
        if std::mem::replace(&mut self.loaded, true) {
            return;
        }
        let s = Store::open(m, PERSCHAR_STORE);
        for key in s.keys_with("perschar_") {
            let model = key.strip_prefix("perschar_").and_then(|h| u64::from_str_radix(h, 16).ok());
            if let (Some(model), Some(g)) = (model, s.get(&key).and_then(parse_handle)) {
                self.known.insert(model, g);
            }
        }
        if !self.known.is_empty() {
            dlog!(Info, "companion", "perschar: {} index(es) kept from earlier runs", self.known.len());
        }
    }

    fn remember(&mut self, m: &Mod, model: u64, g: Guid) {
        if self.known.insert(model, g) == Some(g) {
            return;
        }
        let mut s = Store::open(m, PERSCHAR_STORE);
        s.set(&format!("perschar_{model:016x}"), handle_text(g));
        match s.save() {
            Ok(()) => dlog!(Info, "companion", "perschar: kept index {} for model {model:016x} (used with companion_perschar=use)", handle_text(g)),
            Err(e) => dlog!(Warn, "companion", "perschar: could not keep the index: {e}"),
        }
    }

    /// Logs a native's first answer once.
    fn first(&mut self, bit: u8, name: &str, answer: &str) {
        if self.told & (1 << bit) == 0 {
            self.told |= 1 << bit;
            dlog!(Info, "companion", "perschar: {name} answers ({answer}; not yet confirmed in this build)");
        }
    }

    fn switch_off(&mut self, why: String) {
        dlog!(Warn, "companion", "perschar: {why}: not asking the PERSCHAR natives again this game run");
        self.off = Some(why);
    }

    fn status(&self) -> String {
        match &self.off {
            Some(why) => format!("perschar off ({why})"),
            None => format!(
                "perschar: {} rounds, index -> ped gave it back {} times, another {}; found by index {}, missed {}",
                self.rounds, self.same, self.other, self.used, self.use_missed
            ),
        }
    }
}

/// Says which IDA-only native comes next and flushes the log (a crash then
/// leaves its name as the last line), then calls it.
fn risky(m: &Mod, hash: u64, name: &'static str, args: &Args, on: &str) -> Option<Result4> {
    dlog!(Info, "companion", "perschar: about to call {name}({on}) (IDA-only: a crash here is the answer)");
    debug::flush();
    call(m, hash, name, args)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Off,
    Watch,
    Drive,
    /// Drive, and in a mission the guest is brought to the ped.
    Always,
}

impl Mode {
    /// Whether the ped is steered in this mode.
    fn drives(self) -> bool {
        matches!(self, Mode::Drive | Mode::Always)
    }

    fn index(self) -> usize {
        match self {
            Mode::Off => 0,
            Mode::Watch => 1,
            Mode::Drive => 2,
            Mode::Always => 3,
        }
    }

    fn from_index(i: usize) -> Mode {
        match i {
            0 => Mode::Off,
            2 => Mode::Drive,
            3 => Mode::Always,
            _ => Mode::Watch,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Watch => "watch",
            Mode::Drive => "drive",
            Mode::Always => "always",
        }
    }
}

/// Walks sampled for the log in a game run.
const NAV_SAMPLES: u32 = 40;
/// A player who has come no nearer to the spot for this long is not going:
/// the ped does the walk itself.
const NO_NEARER_FOR: Duration = Duration::from_secs(20);
/// Coming nearer is by at least this.
const NEARER_M: f32 = 1.0;
/// The ped stops this far short of them, and walks the last of it itself.
const BEHIND_M: f32 = 2.0;
/// The guest this near the spot is told to wait there.
const THERE_M: f32 = 2.0;
/// Slower than this at the spot, they have come to it and not run past.
const ARRIVED_MPS: f32 = 1.0;
/// A script that gives the same walk this often will not wait for a player.
const INSISTS: u32 = 8;

/// A step of the drill, asked for by a command.
#[derive(Clone, Copy, Debug)]
enum Drill {
    Spawn,
    Walk(f32),
    /// A sequence: that walk, then a stand-still.
    Sequence(f32),
    /// This player's own ped walks (runs) to a spot on the navigation mesh.
    Me([f32; 3]),
    Act,
    /// This player at the wheel of the nearest car.
    Car,
    /// It is to fight whoever is hostile.
    Fight,
    /// It gets in beside this player (`true`), or out.
    Ride(bool),
    /// It is to stay with this player (`true`), or go to them.
    Company(bool),
    End,
}

/// A walk of the story's that the player is doing in the ped's stead.
#[derive(Debug)]
struct Errand {
    order: Order,
    since: Instant,
    /// The nearest they have been to the spot, and since when.
    nearest: (f32, Instant),
    /// How often the script gave it again meanwhile.
    again: u32,
    /// They were there and walked out of what followed: the ped goes back
    /// only when they do. `Some(true)` once they have left the spot.
    out: Option<bool>,
}

impl Errand {
    fn new(order: Order, at: [f32; 3], now: Instant) -> Self {
        let nearest = (order.walk.flat_distance(at), now);
        Errand { order, since: now, nearest, again: 0, out: None }
    }

    /// Why it is over, for a player at `at` moving at `speed`, with the ped
    /// behind them at `ped`: the ped is to do the rest, or all of it.
    fn over(&mut self, at: [f32; 3], ped: [f32; 3], speed: f32, now: Instant) -> Option<&'static str> {
        let d = self.order.walk.flat_distance(at);
        if d <= self.nearest.0 - NEARER_M {
            self.nearest = (d, now);
        }
        let away = d > self.order.walk.there() + NEARER_M;
        if let Some(left) = &mut self.out {
            *left |= away;
        }
        if self.out == Some(false) {
            None
        } else if self.order.walk.done(at) && self.order.walk.flat_distance(ped) <= self.order.walk.there() + BEHIND_M && speed < ARRIVED_MPS {
            Some(GOT_THERE)
        } else if self.out.is_none() && now.saturating_duration_since(self.nearest.1) >= NO_NEARER_FOR {
            Some("they are not going where the story wants it")
        } else if self.again >= INSISTS {
            Some("the story insists on the walk")
        } else {
            None
        }
    }
}

/// An order to go to or stay with somebody, which the player does loosely.
#[derive(Debug)]
struct Keeping {
    company: orders::Company,
    since: Instant,
    /// Since when they have been too far from them.
    far_since: Option<Instant>,
}

impl Keeping {
    /// Why it is over, `gap` metres from them.
    /// `fights`: they aim or shoot.
    fn over(&mut self, gap: f32, fights: bool, now: Instant) -> Option<&'static str> {
        let (kept, why) = match self.company.kind {
            Kind::GoTo(near) if gap <= near.max(COMPANY_M) => return Some("they are with who the story wants it to go to"),
            Kind::Fight => (fights, "they do not fight"),
            _ => (gap <= STRAYED_M, "they strayed from who the story wants it to be with"),
        };
        if kept {
            self.far_since = None;
            return None;
        }
        let since = *self.far_since.get_or_insert(now);
        (now.saturating_duration_since(since) >= NO_NEARER_FOR).then_some(why)
    }
}

/// Near enough to somebody to have gone to them.
const COMPANY_M: f32 = 2.5;
/// This far off for [`NO_NEARER_FOR`] is not staying with them.
const STRAYED_M: f32 = 40.0;

const GOT_THERE: &str = "they got where the story wants it";

/// How often the found ped is looked at while nobody steers it.
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// What it is doing is logged when it changes, and at least this often.
const LOOK_SAY_EVERY: Duration = Duration::from_secs(5);
/// The task numbers asked about (`GET_IS_TASK_ACTIVE`; a standing player
/// has 14, 16, 19 and 267).
const TASKS: std::ops::Range<i32> = 0..600;
/// The natives a look asks, beyond the tasks: each takes the ped alone.
const LOOKS: [(&str, u64); 5] = [
    ("stopped", n::IS_PED_STOPPED),
    ("still", n::IS_PED_STILL),
    ("walking", n::IS_PED_WALKING),
    ("running", n::IS_PED_RUNNING),
    ("sequence", n::GET_SEQUENCE_PROGRESS),
];

/// What the story's ped is doing, as one look saw it: for telling "the
/// story is moving it" from "it waits beside you".
#[derive(Clone, Debug, PartialEq)]
struct Look {
    /// Metres a second, to one decimal place (so standing still is equal
    /// to standing still).
    speed: String,
    /// The answers of [`LOOKS`], in order (`None`: could not be asked).
    answers: [Option<i32>; 5],
    tasks: Vec<i32>,
}

/// How long the ped has to have been waiting before it is taken over.
const FREE_FOR: Duration = Duration::from_millis(500);

/// Whether a ped stands in one place, by the answers to [`LOOKS`].
fn in_place(answers: &[Option<i32>; 5]) -> bool {
    // Stopped or still: a ped that had not moved since it was made was
    // seen as still and not stopped for many seconds.
    let rests = answers[0] == Some(1) || answers[1] == Some(1);
    let moves = answers[2] == Some(1) || answers[3] == Some(1);
    rests && !moves
}

/// Whether the story has nothing for the ped to do: it stands, with no
/// sequence running. Which tasks it holds does not tell: a ped that waits
/// was seen with a dozen different sets. Anything that could not be asked
/// counts as busy.
fn is_free(answers: &[Option<i32>; 5]) -> bool {
    in_place(answers) && answers[4] == Some(-1)
}

impl Look {
    fn line(&self) -> String {
        let answers: Vec<String> = LOOKS.iter().zip(self.answers).map(|((name, _), a)| format!("{name} {}", a.map_or("?".into(), |a| a.to_string()))).collect();
        format!("speed {} m/s; {}; tasks {:?}", self.speed, answers.join(", "), self.tasks)
    }
}

/// The ped gets into a car in this time, or is no longer taken to be at it.
const BOARDS_FOR: Duration = Duration::from_secs(15);
/// Getting into a car as the story has it takes this long at most.
const BOARD_FOR: Duration = Duration::from_secs(6);
/// Nobody is told out of a car faster than this.
const GET_OUT_MPS: f32 = 2.0;

const NOT_BESIDE: &str = "they are not beside it";

/// `seated`: both sit in this player's car.
///
/// Why the guest may not take the ped over now, or `None` when they may.
/// Pure, so it is tested without the game.
pub fn hold_back(s: &PlayerState, local_scene: bool, distance: f32, taken: bool, seated: bool) -> Option<&'static str> {
    if s.scene || local_scene {
        Some("a cutscene or fade")
    } else if s.vehicle.is_some() && !taken && !seated {
        Some("they are in a vehicle")
    } else if s.dead || s.has(flags::DOWNED) {
        Some("they are down")
    } else if s.has(flags::SWIMMING) {
        Some("they are swimming")
    } else if !taken && !seated && distance > TAKE_M {
        Some(NOT_BESIDE)
    } else {
        None
    }
}

/// How long a scene of the host's must have run before the guest is asked.
/// Before a mission, at once: their game stands still for seconds as it
/// loads the scene, and an ask that is not out by then comes that much later
/// (2026-12-24). In one, their own mission may be about to play it too.
const JOIN_BEFORE: Duration = Duration::ZERO;
const JOIN_WITHIN: Duration = Duration::from_secs(4);
/// Not in the scene's place when further from it than this. A mission's
/// start can be as small as a doorway.
const JOIN_M: f32 = 1.5;
const JOIN_AGAIN: Duration = Duration::from_secs(5);
const JOIN_TRIES: u8 = 3;

/// Where this player stood as a scene began. The scene puts them in its own
/// place, a frame or two before the game says that it plays: that jump is
/// not to be taken for the mission's start.
#[derive(Debug, Default)]
struct Start {
    at: Option<([f32; 3], Instant)>,
    /// The last step's length, and where they stood before a jump, and when.
    step: f32,
    before_jump: Option<([f32; 3], Instant)>,
}

/// In one frame, further than this and this many times the last step is a
/// jump; driving on is not.
const JUMP_M: f32 = 0.7;
const JUMP_TIMES: f32 = 3.0;
/// A scene this soon after a jump made it.
const JUMP_SCENE: Duration = Duration::from_millis(700);

impl Start {
    /// Each frame outside a scene.
    fn stood(&mut self, at: [f32; 3], now: Instant) {
        if let Some((last, _)) = self.at {
            let step = at.iter().zip(last).map(|(a, b)| (a - b).powi(2)).sum::<f32>().sqrt();
            if step > JUMP_M && step > self.step * JUMP_TIMES {
                self.before_jump = Some((last, now));
            }
            self.step = step;
        }
        self.at = Some((at, now));
    }

    /// Where the scene that plays began.
    fn spot(&self) -> Option<[f32; 3]> {
        let (at, last) = self.at?;
        Some(self.before_jump.filter(|(_, t)| last.saturating_duration_since(*t) < JUMP_SCENE).map_or(at, |(b, _)| b))
    }
}

/// Where the guest is brought as the mission starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JoinAt {
    /// Where this player stood when the scene began: the mission's start,
    /// so that the guest's game starts it too and shows its scene.
    Start,
    /// The story's own ped of the guest's character, for them to take over.
    Ped,
}

/// Bringing the guest into a mission: to its start while this player sees
/// its scene, and to the story's ped as soon as nobody is in a scene.
#[derive(Debug, Default)]
struct Join {
    scene_since: Option<Instant>,
    /// A mission ran as it began.
    within: bool,
    /// A scene of the mission is over and they are not at the ped yet.
    due: bool,
    tries: u8,
    last: Option<Instant>,
}

impl Join {
    /// Whether to ask them over now. `mine`/`theirs`: in a scene.
    /// `from_start`/`from_ped`: how far they are from each.
    /// `mission`: one runs here.
    fn step(&mut self, now: Instant, mission: bool, mine: bool, theirs: bool, from_start: f32, from_ped: f32) -> Option<JoinAt> {
        let at = if mine {
            let since = *self.scene_since.get_or_insert_with(|| {
                self.tries = 0;
                self.last = None;
                self.within = mission;
                now
            });
            if now.saturating_duration_since(since) < if self.within { JOIN_WITHIN } else { JOIN_BEFORE } {
                return None;
            }
            self.due = true;
            if theirs || from_start <= JOIN_M {
                return None;
            }
            JoinAt::Start
        } else {
            if self.scene_since.take().is_some() {
                self.tries = 0;
                self.last = None;
            }
            if !self.due || theirs {
                return None;
            }
            if from_ped <= TAKE_M {
                self.due = false;
                return None;
            }
            JoinAt::Ped
        };
        if self.last.is_some_and(|t| now.saturating_duration_since(t) < JOIN_AGAIN) {
            return None;
        }
        if self.tries >= JOIN_TRIES {
            self.due &= mine;
            return None;
        }
        self.tries += 1;
        self.last = Some(now);
        Some(at)
    }
}

/// The ped, as found.
#[derive(Clone, Copy, Debug)]
struct Found {
    ped: Guid,
    model: u64,
    since: Instant,
}

/// A take-over in progress.
#[derive(Debug)]
struct Taken {
    since: Instant,
    last_order: Option<(Instant, Step)>,
    prev_flags: u16,
    airborne_until: Option<Instant>,
    /// They were in a vehicle a moment ago.
    rode: bool,
    weapon: u32,
    /// The weapon in its hand when taken over, put back when let go.
    weapon_before: u32,
    /// Recent snaps (the mission putting it back makes many).
    snaps: Vec<Instant>,
    /// The furthest it has been from the guest since the last log.
    drift_max: f32,
    drift_logged: Option<Instant>,
}

#[derive(Default)]
pub struct Companion {
    mode: Mode,
    found: Option<Found>,
    last_search: Option<Instant>,
    taken: Option<Taken>,
    /// The last look at the ped while nobody steers it: when, what it
    /// saw, and when that was last logged.
    looked: Option<(Instant, Look, Instant)>,
    /// The task natives are watched (always mode, once a game run): how
    /// many could be.
    tasks_watched: Option<usize>,
    /// Since when the looks have found the ped free (see [`Look::free`]).
    free_since: Option<Instant>,
    /// A walk the story gave the steered ped, which the player is doing.
    errand: Option<Errand>,
    keeping: Option<Keeping>,
    /// The guest sees the mission's enemies (the crowd is shared), so a
    /// fight can be theirs.
    pub enemies_shown: bool,
    /// The seat beside this player the ped is in, and whether it is in any
    /// vehicle.
    seat: Option<i8>,
    in_car: bool,
    /// The story has it get into a vehicle, until then at most.
    boards_until: Option<Instant>,
    /// On the guest: since when they have been getting in or out as told.
    obeying: Option<Instant>,
    /// On the guest: the spot marked for them, and its map marker.
    marked: Option<([f32; 3], Option<i32>)>,
    /// Where the ped is and what it is there for, for the guest.
    story: Option<StoryPed>,
    errands_given: u32,
    errands_done: u32,
    /// The drill is on: no mission is needed for the ped to be theirs.
    drill: bool,
    drill_want: Option<Drill>,
    nav_samples: u32,
    /// The story being busy with the ped was last said (always mode).
    busy_said: Option<Instant>,
    /// A look has been taken this game run (its natives are named first).
    looked_once: bool,
    /// Bringing the guest into a mission that starts (always mode), and
    /// where this player last stood outside a scene.
    join: Join,
    start: Start,
    /// When the guest was last asked to come to the ped (always mode).
    asked: Option<Instant>,
    /// Not taken over again before this.
    not_before: Option<Instant>,
    /// When it was last asked whether it waits, and since when it has been
    /// in one place with something still to do.
    asked_waits: Option<Instant>,
    posing_since: Option<Instant>,
    /// The spot of the last walk given back to the ped, and whether the
    /// player has since walked out of what followed there.
    last_spot: Option<[f32; 3]>,
    walked_out: bool,
    /// The model last looked for, and whether "same character" was told.
    looked_for: Option<u64>,
    told_same: bool,
    /// The model to look for, as last worked out, and when.
    target: Option<(Option<u64>, Instant)>,
    /// When the found ped was last checked.
    checked: Option<Instant>,
    probe_now: bool,
    /// Notes for lib to mark in both logs.
    pub marks: Vec<String>,
    finds: u32,
    takes: u32,
    orders: u64,
    snaps: u64,
    /// Why it was let go, and how often (for the session summary).
    let_go_why: BTreeMap<&'static str, u32>,
    /// The furthest the taken-over ped has been from the guest this session.
    drift_max: f32,
    perschar: PerscharProbe,
    /// `companion_perschar`, as last read from the settings.
    perschar_mode: Perschar,
}

impl Companion {
    /// The ped while it is taken over: lib hides the stand-in, and the
    /// host's street leaves it out of what the guest is sent.
    pub fn taken_ped(&self) -> Option<Guid> {
        self.taken.as_ref().and(self.found.map(|f| f.ped))
    }

    /// Gives the ped back to the mission. In a cutscene or fade its tasks
    /// are left alone (the scene drives it); otherwise they are cleared, so
    /// the mission tasks it afresh. Its weapon is put back; whether it
    /// ignored events before can't be read, so it is set to not ignoring.
    /// Looks at the found ped while nobody steers it, and logs what it is
    /// doing when that changes (and now and then): what its own tasks look
    /// like when the story walks it somewhere, against when it waits.
    fn look(&mut self, m: &Mod, ped: Guid, me: Guid, now: Instant) {
        if self.looked.as_ref().is_some_and(|(at, ..)| now.saturating_duration_since(*at) < LOOK_EVERY) {
            return;
        }
        if !self.looked_once {
            self.looked_once = true;
            let names: Vec<&str> = LOOKS.iter().map(|l| l.0).collect();
            dlog!(Info, "companion", "look: asking about the story's ped for the first time: GET_IS_TASK_ACTIVE for tasks {TASKS:?}, then {names:?} (a crash here is one of these)");
            debug::flush();
        }
        let speed = world::velocity(m, ped).map_or("?".into(), |v| format!("{:.1}", (v.x * v.x + v.y * v.y + v.z * v.z).sqrt()));
        let mut answers = [None; 5];
        for (answer, (name, hash)) in answers.iter_mut().zip(LOOKS) {
            *answer = call(m, hash, name, &Args::new().guid(ped)).map(|r| r.int());
        }
        let tasks = TASKS.filter(|t| m.call(n::GET_IS_TASK_ACTIVE, &Args::new().guid(ped).int(*t)).is_some_and(|r| r.bool())).collect();
        let look = Look { speed, answers, tasks };
        let said = match &self.looked {
            Some((_, last, said)) if *last == look && now.saturating_duration_since(*said) < LOOK_SAY_EVERY => *said,
            _ => {
                let gap = match (world::coords(m, ped), world::coords(m, me)) {
                    (Some(a), Some(b)) => format!("{:.1} m from you", world::flat_distance(a, b)),
                    _ => "place unknown".into(),
                };
                dlog!(Info, "companion", "look: {}; {gap}", look.line());
                now
            }
        };
        self.looked = Some((now, look, said));
    }

    /// Whether the ped the story has is waiting (see [`Look::free`]), or
    /// holds a pose. Cheap, so that the player has it back soon.
    fn ask_waits(&mut self, m: &Mod, ped: Guid, now: Instant) {
        if self.asked_waits.is_some_and(|t| now.saturating_duration_since(t) < WAITS_EVERY) {
            return;
        }
        self.asked_waits = Some(now);
        let mut answers = [None; 5];
        for (answer, (name, hash)) in answers.iter_mut().zip(LOOKS) {
            *answer = call(m, hash, name, &Args::new().guid(ped)).map(|r| r.int());
        }
        let at_it = |task: i32| m.call(n::GET_SCRIPT_TASK_STATUS, &Args::new().guid(ped).int(task).int(0)).is_some_and(|r| r.int() == 1);
        let acts = at_it(orders::STATUS_ANIM_SCENE);
        let free = is_free(&answers) && !acts && !at_it(orders::STATUS_WALK) && !at_it(orders::STATUS_SEQUENCE);
        // With the mission in both games, the guest's own copy has told them
        // where to be. Only a scene, or a car, still has the ped.
        let free = free || (crate::missions::both() && !acts && !self.in_car && self.boards_until.is_none());
        let since = |is: bool, since: Option<Instant>| is.then(|| since.unwrap_or(now));
        self.free_since = since(free, self.free_since);
        self.posing_since = since(!free && !acts && in_place(&answers), self.posing_since);
    }

    /// Logs the walk the watcher sampled, with how far each place its
    /// target could be kept is from the ped it was given to.
    fn nav_sample(&mut self, m: &Mod) {
        let Some((ped, raw)) = orders::sample() else { return };
        if self.nav_samples >= NAV_SAMPLES {
            return;
        }
        self.nav_samples += 1;
        let at = world::coords(m, ped);
        dlog!(Info, "companion", "walk sample {}: a script gave ped {ped} (at {}) a walk; settings as floats {:?}, read as {:?}", self.nav_samples, at.map_or("?".into(), debug::v), raw.floats(), at.and_then(|a| raw.walk([a.x, a.y, a.z])));
    }

    /// In always mode, in a mission, a ped that is found is the guest's
    /// whether or not they have reached it yet.
    fn theirs_already(&self) -> bool {
        self.mode == Mode::Always && self.found.is_some() && (crate::missions::in_mission() || self.drill)
    }

    /// The drill: what a mission does with its partner's ped, done by the
    /// mod, so the take-over can be tried with no mission running.
    fn drill_step(&mut self, m: &Mod, f: &Frame) {
        let Some(want) = self.drill_want.take() else { return };
        let Some(me) = f.me else { return };
        let said = match want {
            Drill::Spawn => (|| {
                let s = f.them?;
                let model = partner::model_for(m, s, f.partner.role);
                let at = world::coords(m, me)?;
                let heading = world::heading(m, me).unwrap_or(0.0);
                let (fx, fy) = (-(heading.to_radians()).sin(), heading.to_radians().cos());
                let spot = Vector3::new(at.x + fx * 3.0, at.y + fy * 3.0, at.z);
                self.drill = true;
                Some(format!("asked for a ped of model {model:016x} at {}: {:?}", debug::v(spot), world::create_ped(m, model, spot, heading + 180.0)))
            })(),
            Drill::Walk(by) => (|| {
                let ped = self.found?.ped;
                let at = world::coords(m, ped)?;
                let heading = world::heading(m, ped).unwrap_or(0.0);
                let (fx, fy) = (-(heading.to_radians()).sin(), heading.to_radians().cos());
                let to = Vector3::new(at.x + fx * by, at.y + fy * by, at.z);
                let mut s = NavSettings::to(to, 1.0);
                let p = s.pointer();
                let r = call(m, n::TASK_FOLLOW_NAV_MESH_TO_COORD, "TASK_FOLLOW_NAV_MESH_TO_COORD", &Args::new().guid(ped).ptr(p));
                // The mod's own calls are kept from its watchers, so the
                // watcher is told as a script's call would tell it.
                let cells = [ped.low, ped.high, p as u64];
                orders::on_task(n::TASK_FOLLOW_NAV_MESH_TO_COORD, cells.as_ptr(), 3, std::ptr::null());
                Some(format!("gave {ped} a walk of {by:.0} m to {} as a script would: {}", debug::v(to), if r.is_some() { "called" } else { "the call failed" }))
            })(),
            Drill::Sequence(by) => (|| {
                let ped = self.found?.ped;
                let at = world::coords(m, ped)?;
                let heading = world::heading(m, ped).unwrap_or(0.0);
                let (fx, fy) = (-(heading.to_radians()).sin(), heading.to_radians().cos());
                let to = Vector3::new(at.x + fx * by, at.y + fy * by, at.z);
                let mut s = NavSettings::to(to, 1.0);
                let p = s.pointer();
                let mut id = 0i64;
                let nobody = Guid { low: 0, high: 0 };
                // As above, the watcher is told of each call after it.
                let told = |task: u64, cells: &[u64]| orders::on_task(task, cells.as_ptr(), cells.len() as i32, std::ptr::null());
                call(m, n::OPEN_SEQUENCE_TASK, "OPEN_SEQUENCE_TASK", &Args::new().ptr(&mut id))?;
                told(n::OPEN_SEQUENCE_TASK, &[&raw const id as u64]);
                call(m, n::TASK_FOLLOW_NAV_MESH_TO_COORD, "TASK_FOLLOW_NAV_MESH_TO_COORD", &Args::new().guid(nobody).ptr(p));
                told(n::TASK_FOLLOW_NAV_MESH_TO_COORD, &[0, 0, p as u64]);
                call(m, n::TASK_STAND_STILL, "TASK_STAND_STILL", &Args::new().guid(nobody).int(4000));
                told(n::TASK_STAND_STILL, &[0, 0, 4000]);
                call(m, n::CLOSE_SEQUENCE_TASK, "CLOSE_SEQUENCE_TASK", &Args::new().int(id as i32));
                told(n::CLOSE_SEQUENCE_TASK, &[id as u32 as u64]);
                let given = call(m, n::TASK_PERFORM_SEQUENCE, "TASK_PERFORM_SEQUENCE", &Args::new().guid(ped).int(id as i32));
                told(n::TASK_PERFORM_SEQUENCE, &[ped.low, ped.high, id as u32 as u64]);
                let number = id as i32;
                call(m, n::CLEAR_SEQUENCE_TASK, "CLEAR_SEQUENCE_TASK", &Args::new().ptr(&mut id));
                Some(format!("gave {ped} sequence {number} (a walk of {by:.0} m to {}, then 4 s standing) as a script would, and cleared it: {}", debug::v(to), if given.is_some() { "called" } else { "the call failed" }))
            })(),
            Drill::Me(to) => {
                let to = Vector3::new(to[0], to[1], to[2]);
                let mut s = NavSettings::to(to, 2.0);
                let r = call(m, n::TASK_FOLLOW_NAV_MESH_TO_COORD, "TASK_FOLLOW_NAV_MESH_TO_COORD", &Args::new().guid(me).ptr(s.pointer()));
                Some(format!("sent your own ped running to {}: {}", debug::v(to), if r.is_some() { "called" } else { "the call failed" }))
            }
            Drill::Act => (|| {
                let ped = self.found?.ped;
                let r = call(m, n::TASK_STAND_STILL, "TASK_STAND_STILL", &Args::new().guid(ped).int(3000));
                let cells = [ped.low, ped.high, 3000];
                orders::on_task(n::TASK_STAND_STILL, cells.as_ptr(), 3, std::ptr::null());
                Some(format!("gave {ped} a 3 s stand-still as a script would: {}", if r.is_some() { "called" } else { "the call failed" }))
            })(),
            Drill::Company(stay) => (|| {
                let ped = self.found?.ped;
                let args = Args::new().guid(ped).guid(me);
                // As the game's scripts give them.
                let (task, name, args, cells) = if stay {
                    let args = args.vector(Vector3::new(0.0, -1.5, 0.0)).float(1.5).int(-1).float(1.75).int(0).int(1).int(0).int(0).int(0);
                    let cells = vec![ped.low, ped.high, me.low, me.high, u64::from((-1.5f32).to_bits()) << 32, 0, u64::from(1.5f32.to_bits()), u64::from(u32::MAX), u64::from(1.75f32.to_bits()), 0, 1, 0, 0, 0];
                    (n::TASK_FOLLOW_TO_OFFSET_OF_ENTITY, "TASK_FOLLOW_TO_OFFSET_OF_ENTITY", args, cells)
                } else {
                    let cells = vec![ped.low, ped.high, me.low, me.high, 20000, u64::from(1.5f32.to_bits()), u64::from(1.25f32.to_bits())];
                    (n::TASK_GO_TO_ENTITY, "TASK_GO_TO_ENTITY", args.int(20000).float(1.5).float(1.25), cells)
                };
                let r = call(m, task, name, &args);
                orders::on_task(task, cells.as_ptr(), cells.len() as i32, std::ptr::null());
                Some(format!("told {ped} to {} you as a script would: {}", if stay { "stay with" } else { "go to" }, if r.is_some() { "called" } else { "the call failed" }))
            })(),
            Drill::Fight => (|| {
                let ped = self.found?.ped;
                // As the game's scripts give it: 100 m around it.
                let args = Args::new().guid(ped).guid(ped).float(100.0).int(-1).int(128).int(16).int(0).float(-1.0);
                let r = call(m, n::TASK_COMBAT_HATED_TARGETS, "TASK_COMBAT_HATED_TARGETS", &args);
                let cells = [ped.low, ped.high, ped.low, ped.high, u64::from(100.0f32.to_bits()), u64::from(u32::MAX), 128, 16, 0, u64::from((-1.0f32).to_bits())];
                orders::on_task(n::TASK_COMBAT_HATED_TARGETS, cells.as_ptr(), cells.len() as i32, std::ptr::null());
                Some(format!("told {ped} to fight as a script would: {}", if r.is_some() { "called" } else { "the call failed" }))
            })(),
            Drill::Car => (|| {
                let car = world::closest_vehicle(m, world::coords(m, me)?, 40.0, 0)?;
                world::put_in(m, me, car, -1);
                Some(format!("put you at the wheel of {car}"))
            })(),
            Drill::Ride(gets_in) => (|| {
                let ped = self.found?.ped;
                let car = world::vehicle_of(m, me)?;
                let task = if gets_in {
                    world::board(m, ped, car, 0);
                    n::TASK_ENTER_VEHICLE
                } else {
                    world::leave_vehicle(m, ped, car);
                    n::TASK_LEAVE_VEHICLE
                };
                let cells = [ped.low, ped.high, car.low, car.high];
                orders::on_task(task, cells.as_ptr(), 4, std::ptr::null());
                Some(format!("told {ped} to get {} your car as a script would", if gets_in { "into" } else { "out of" }))
            })(),
            Drill::End => {
                self.drill = false;
                Some("over: a mission is needed again".to_owned())
            }
        };
        dlog!(Info, "companion", "drill: {}", said.unwrap_or_else(|| "not possible now (no partner, no ped found, or no place)".into()));
    }

    /// Whether the stand-in is to be hidden: the ped is taken over, or
    /// (always mode) is there to be.
    pub fn stand_aside(&self) -> bool {
        self.taken.is_some() || self.theirs_already()
    }

    /// On the guest: into and out of the host's car as the story has it.
    /// On the guest: the story's wish as an objective of the game's own
    /// look, with its marker on the map and compass.
    fn show_objective(&mut self, m: &Mod, f: &Frame) {
        let story = f.them.and_then(|t| t.story).filter(|_| !f.local_scene);
        let to = match story {
            Some(StoryPed::Wanted { to, .. }) => Some(to),
            _ => None,
        };
        if self.marked.map(|(at, _)| at) != to {
            if let Some(b) = self.marked.take().and_then(|(_, b)| b) {
                world::remove_blip(m, b);
            }
            self.marked = to.map(|at| (at, world::add_objective_blip(m, Vector3::new(at[0], at[1], at[2]))));
            if let Some((at, b)) = self.marked {
                dlog!(Info, "companion", "the host's story wants you at {}: objective marker {b:?}", debug::a3(at));
            }
        }
        let (Some(story), Some(me)) = (story, f.me_state) else { return };
        // The marker is on the map and compass, which a mission may hide:
        // the spot itself is shown as well.
        if let Some(at) = to {
            let at = Vector3::new(at[0], at[1], at[2] + 1.0);
            let gap = world::flat_distance(Vector3::new(me.pos[0], me.pos[1], me.pos[2]), at);
            if let Some((x, y)) = world::screen_point(m, at) {
                crate::host::label(&crate::hud::distance_text(gap), x, y, 1.2, SPOT);
            }
        }
        let host = f.partner.role.map_or(f.partner.name.as_str(), |r| r.name());
        let spans: Vec<(String, u32)> = story_words(&story, me.pos, host).into_iter().map(|(t, target)| (t, if target { TARGET } else { PLAIN })).collect();
        if !spans.is_empty() {
            crate::host::objective(spans, crate::missions::in_mission());
        }
    }

    fn obey(&mut self, m: &Mod, f: &Frame) {
        let (Some(me), Some(story)) = (f.me, f.them.and_then(|t| t.story)) else {
            self.obeying = None;
            return;
        };
        let mine = world::vehicle_of(m, me);
        let long = |t: Instant, by: Duration| t.elapsed() >= by;
        match (story, f.their_car, mine) {
            (StoryPed::Rides { seat, .. }, Some(car), None) => match self.obeying {
                None => {
                    dlog!(Info, "companion", "the host's story has you in seat {seat} of their car: getting in");
                    world::board(m, me, car, i32::from(seat));
                    self.obeying = Some(Instant::now());
                }
                Some(t) if long(t, BOARD_FOR) => {
                    dlog!(Info, "companion", "getting in took over {} s: put in seat {seat}", BOARD_FOR.as_secs());
                    world::put_in(m, me, car, i32::from(seat));
                    self.obeying = Some(Instant::now());
                }
                Some(_) => {}
            },
            (StoryPed::Out { .. }, _, Some(car)) => {
                let slow = world::velocity(m, car).is_none_or(|v| v.x.hypot(v.y) < GET_OUT_MPS);
                if slow && self.obeying.is_none_or(|t| long(t, BOARD_FOR)) {
                    dlog!(Info, "companion", "the host's story has your character on foot: getting out");
                    world::leave_vehicle(m, me, car);
                    self.obeying = Some(Instant::now());
                }
            }
            _ => self.obeying = None,
        }
    }

    /// For the guest: what the story has its ped of their character do.
    pub fn story_ped(&self) -> Option<StoryPed> {
        self.story
    }

    fn let_go(&mut self, m: &Mod, why: &'static str) {
        self.let_go_in(m, why, false);
    }

    fn let_go_in(&mut self, m: &Mod, why: &'static str, scene: bool) {
        let Some(t) = self.taken.take() else { return };
        orders::steer(None);
        let errand = self.errand.take();
        let keeping = self.keeping.take();
        let asked = orders::stand_for(None);
        *self.let_go_why.entry(why).or_default() += 1;
        self.drift_max = self.drift_max.max(t.drift_max);
        let in_car = self.found.is_some_and(|f| world::vehicle_of(m, f.ped).is_some());
        self.not_before = Some(Instant::now() + if in_car { RETAKE_AFTER } else if scene || errand.is_some() || keeping.is_some() { RETAKE_AFTER_STORY } else { RETAKE_AFTER });
        if let Some(f) = self.found
            && world::exists(m, f.ped)
        {
            world::block_events(m, f.ped, false);
            if t.weapon_before != 0 && t.weapon_before != t.weapon {
                world::equip(m, f.ped, t.weapon_before, false);
            }
            // The scene drives it, or it has just been given something;
            // else it goes on with the walk they had for it, if any.
            match errand {
                _ if scene => {}
                Some(e) => {
                    self.last_spot = Some(e.order.walk.to);
                    let (what, spot) = (e.order.describe(), debug::a3(e.order.walk.to));
                    let gave = e.order.give(m, f.ped);
                    dlog!(Info, "companion", "always: the ped was given {gave} back ({what}, to {spot}) after {:.1} s; scripts asked after it {asked} times meanwhile", e.since.elapsed().as_secs_f32());
                }
                None => match keeping {
                    Some(k) => {
                        let gave = k.company.give(m);
                        dlog!(Info, "companion", "always: the ped was told again to go to {} ({gave}) after {:.1} s", k.company.with, k.since.elapsed().as_secs_f32());
                    }
                    // Clearing its tasks would throw it out of a car.
                    None if world::vehicle_of(m, f.ped).is_some() => {}
                    None => world::stop(m, f.ped),
                },
            }
        }
        dlog!(
            Info,
            "companion",
            "let go of the story's ped after {:.1} s: {why}",
            t.since.elapsed().as_secs_f32()
        );
        self.marks.push(format!("companion: let go ({why})"));
    }

    fn forget(&mut self, m: &Mod, why: &'static str) {
        self.let_go(m, why);
        if let Some(f) = self.found.take() {
            dlog!(Info, "companion", "no longer following the story's ped {}: {why}", f.ped);
        }
    }

    /// The model the guest plays, when it differs from this player's;
    /// worked out once a [`CHECK_EVERY`].
    fn target(&mut self, m: &Mod, f: &Frame, me: Guid, s: &PlayerState, now: Instant) -> Option<u64> {
        if let Some((t, at)) = self.target
            && now.saturating_duration_since(at) < CHECK_EVERY
        {
            return t;
        }
        let t = self.work_out_target(m, f, me, s);
        self.target = Some((t, now));
        t
    }

    fn work_out_target(&mut self, m: &Mod, f: &Frame, me: Guid, s: &PlayerState) -> Option<u64> {
        let model = partner::model_for(m, s, f.partner.role);
        let mine = world::model_of(m, me);
        if mine == Some(model) {
            if !self.told_same {
                self.told_same = true;
                dlog!(Info, "companion", "you both play the same character ({model:016x}): there is no story ped of theirs to take over");
            }
            return None;
        }
        self.told_same = false;
        if self.looked_for != Some(model) {
            self.looked_for = Some(model);
            dlog!(Info, "companion", "looking for the story's own ped of model {model:016x} near you (mode {})", self.mode.word());
        }
        Some(model)
    }

    /// Looks for the ped near the host, once a [`SEARCH_EVERY`].
    fn search(&mut self, m: &Mod, f: &Frame, me: Guid, model: u64, now: Instant) {
        if self.last_search.is_some_and(|t| now.saturating_duration_since(t) < SEARCH_EVERY) {
            return;
        }
        self.last_search = Some(now);
        // The stand-in is the same model: until it exists (and so can be
        // left out) a search could take it for the story's ped.
        if f.stand_in.is_none() {
            return;
        }
        let Some(my_at) = world::coords(m, me) else { return };
        let not = [Some(me), f.stand_in];
        if let Some(ped) = self.by_index(m, model, &not) {
            let d = world::coords(m, ped).map_or(f32::NAN, |at| world::flat_distance(at, my_at));
            self.finds += 1;
            self.found = Some(Found { ped, model, since: now });
            dlog!(Info, "companion", "found the story's ped {ped} of model {model:016x} by its PERSCHAR index, {d:.1} m from you");
            return;
        }
        let Ok(near) = crate::crowd::peds_near(m, me) else { return };
        let best = near
            .into_iter()
            .filter(|g| g.is_some() && !not.contains(&Some(*g)))
            .filter(|&g| world::model_of(m, g) == Some(model) && !world::is_dead(m, g))
            .filter_map(|g| world::coords(m, g).map(|at| (g, world::flat_distance(at, my_at))))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let Some((ped, d)) = best else { return };
        self.finds += 1;
        self.found = Some(Found { ped, model, since: now });
        let mission = crate::crowd::mission_entity(m, ped);
        dlog!(
            Info,
            "companion",
            "found the story's ped {ped} of model {model:016x}, {d:.1} m from you; mission entity {mission:?}; in a mission (by the list) {}{}",
            crate::missions::in_mission(),
            crate::missions::mission().map_or(String::new(), |h| format!(" ({h:#010x})"))
        );
        m.notify(
            &format!(
                "co-op: found the story's {} (AI). {}",
                if model == world::LUCIA { "Lucia" } else if model == world::JASON { "Jason" } else { "partner" },
                match self.mode {
                    Mode::Drive => "Your partner takes it over by walking up to it.",
                    Mode::Always => "In a mission your partner is asked to come to it, and takes it over.",
                    _ => "Take-over is off (Co-op menu > Story companion).",
                }
            ),
            6000,
        );
    }

    /// With `companion_perschar=use`: the ped the kept index for `model`
    /// gives, when it is valid, exists, is alive, is that model and is not
    /// one of `not`. `None` otherwise (the search by model follows).
    fn by_index(&mut self, m: &Mod, model: u64, not: &[Option<Guid>]) -> Option<Guid> {
        if self.perschar_mode != Perschar::Use || self.perschar.off.is_some() {
            return None;
        }
        self.perschar.load(m);
        let g = *self.perschar.known.get(&model)?;
        let now = Instant::now();
        if self.perschar.use_last.is_some_and(|t| now.saturating_duration_since(t) < USE_EVERY) {
            return None;
        }
        self.perschar.use_last = Some(now);
        let on = handle_text(g);
        let valid = risky(m, n::_IS_PERSISTENT_CHARACTER_VALID, "_IS_PERSISTENT_CHARACTER_VALID", &Args::new().guid(g), &on);
        match judge_bool("_IS_PERSISTENT_CHARACTER_VALID", valid) {
            Err(why) => {
                self.perschar.switch_off(why);
                return None;
            }
            Ok(false) => {
                self.perschar.use_missed += 1;
                if !std::mem::replace(&mut self.perschar.told_use, true) {
                    dlog!(Info, "companion", "perschar use: the kept index {on} is not valid now: searching by model");
                }
                return None;
            }
            Ok(true) => {}
        }
        let r = risky(m, n::_GET_PERSCHAR_PED_INDEX, "_GET_PERSCHAR_PED_INDEX", &Args::new().guid(g), &on);
        let ped = match judge_handle("_GET_PERSCHAR_PED_INDEX", r) {
            Err(why) => {
                self.perschar.switch_off(why);
                return None;
            }
            Ok(p) => p,
        };
        let ok = ped.filter(|&p| {
            !not.contains(&Some(p)) && world::exists(m, p) && world::model_of(m, p) == Some(model) && !world::is_dead(m, p)
        });
        if ok.is_some() {
            self.perschar.used += 1;
        } else {
            self.perschar.use_missed += 1;
        }
        if !std::mem::replace(&mut self.perschar.told_use, true) {
            dlog!(
                Info,
                "companion",
                "perschar use: the kept index {on} gave ped {} ({})",
                ped.map_or("none".into(), |p| p.to_string()),
                if ok.is_some() { "taken" } else { "not the story's ped of that model: searching by model" }
            );
        }
        ok
    }

    /// With `companion_perschar=log|use`: asks the IDA-only `PERSCHAR`
    /// natives about the found ped, one at a time, each only after the one
    /// before gave a sane answer. At most once a [`PERSCHAR_EVERY`] (at once
    /// for a newly found ped), [`PERSCHAR_ROUNDS`] times a run.
    ///
    /// Argument shapes, from the catalogue (`natives.rs`, IDA only):
    /// - `Ped _GET_PERSCHAR_INDEX_FROM_PED_INDEX(Entity p0)`: the ped's
    ///   16-byte guid in; a 16-byte answer out. Guess: the index is the same
    ///   16-byte persistent-character handle `_CREATE_PERSISTENT_CHARACTER`
    ///   gives (two slots), so it is kept whole.
    /// - `bool _IS_PERSISTENT_CHARACTER_VALID(Entity p0)`,
    ///   `Ped _GET_PERSCHAR_PED_INDEX(Entity p0)` and
    ///   `bool _IS_PERSISTENT_CHARACTER_DEAD(Entity p0)`: that handle in.
    /// - `Any _GET_PERSCHAR_MODEL_NAME(int p0)`: an int in. Guess: the
    ///   handle's low 32 bits. The answer is logged raw and compared with
    ///   the model hash; it is never read as a string pointer.
    fn perschar_round(&mut self, m: &Mod, found: Found, now: Instant) {
        let p = &mut self.perschar;
        if self.perschar_mode == Perschar::Off || p.off.is_some() {
            return;
        }
        let fresh = p.ped != Some(found.ped);
        if !fresh && p.last.is_some_and(|t| now.saturating_duration_since(t) < PERSCHAR_EVERY) {
            return;
        }
        if p.rounds >= PERSCHAR_ROUNDS {
            return;
        }
        p.ped = Some(found.ped);
        p.last = Some(now);
        p.rounds += 1;
        p.load(m);
        let ped = found.ped;
        let on = ped.to_string();
        // 1. ped -> index.
        let r = risky(m, n::_GET_PERSCHAR_INDEX_FROM_PED_INDEX, "_GET_PERSCHAR_INDEX_FROM_PED_INDEX", &Args::new().guid(ped), &on);
        let index = match judge_handle("_GET_PERSCHAR_INDEX_FROM_PED_INDEX", r) {
            Err(why) => return p.switch_off(why),
            Ok(None) => {
                p.first(0, "_GET_PERSCHAR_INDEX_FROM_PED_INDEX", "none for this ped");
                dlog!(Info, "companion", "perschar: ped {ped} has no persistent-character index (not a PERSCHAR, or the guess at the shape is wrong)");
                return;
            }
            Ok(Some(g)) => g,
        };
        let on = handle_text(index);
        p.first(0, "_GET_PERSCHAR_INDEX_FROM_PED_INDEX", &format!("index {on}"));
        dlog!(Info, "companion", "perschar: ped {ped} -> index {on}");
        // 2. Is it valid?
        let r = risky(m, n::_IS_PERSISTENT_CHARACTER_VALID, "_IS_PERSISTENT_CHARACTER_VALID", &Args::new().guid(index), &on);
        match judge_bool("_IS_PERSISTENT_CHARACTER_VALID", r) {
            Err(why) => return p.switch_off(why),
            Ok(v) => {
                p.first(1, "_IS_PERSISTENT_CHARACTER_VALID", &v.to_string());
                dlog!(Info, "companion", "perschar: index {on} valid {v}");
                if !v {
                    return;
                }
            }
        }
        // 3. index -> ped: the found one?
        let r = risky(m, n::_GET_PERSCHAR_PED_INDEX, "_GET_PERSCHAR_PED_INDEX", &Args::new().guid(index), &on);
        match judge_handle("_GET_PERSCHAR_PED_INDEX", r) {
            Err(why) => return p.switch_off(why),
            Ok(back) => {
                let same = back == Some(ped);
                p.first(2, "_GET_PERSCHAR_PED_INDEX", &format!("ped {}", back.map_or("none".into(), |g| g.to_string())));
                if same {
                    p.same += 1;
                    dlog!(Info, "companion", "perschar: index {on} -> ped {ped}: the found ped (index -> ped works)");
                    p.remember(m, found.model, index);
                } else {
                    p.other += 1;
                    dlog!(Info, "companion", "perschar: index {on} -> ped {}, not the found ped {ped}", back.map_or("none".into(), |g| g.to_string()));
                }
            }
        }
        // 4. Its model (an int in: the guess is the index's low 32 bits).
        let id = index.low as u32 as i32;
        let r = risky(m, n::_GET_PERSCHAR_MODEL_NAME, "_GET_PERSCHAR_MODEL_NAME", &Args::new().int(id), &id.to_string());
        let Some(r) = r else {
            return p.switch_off("_GET_PERSCHAR_MODEL_NAME could not be called".into());
        };
        let matches = model_matches(r.0[0], found.model);
        p.first(3, "_GET_PERSCHAR_MODEL_NAME", &format!("{:#018x} {:#018x}", r.0[0], r.0[1]));
        dlog!(Info, "companion", "perschar: model name of {id}: {:#018x} {:#018x} ({} the found ped's model {:016x})", r.0[0], r.0[1], if matches { "matches" } else { "does not match" }, found.model);
        // 5. Dead?
        let r = risky(m, n::_IS_PERSISTENT_CHARACTER_DEAD, "_IS_PERSISTENT_CHARACTER_DEAD", &Args::new().guid(index), &on);
        match judge_bool("_IS_PERSISTENT_CHARACTER_DEAD", r) {
            Err(why) => p.switch_off(why),
            Ok(dead) => {
                p.first(4, "_IS_PERSISTENT_CHARACTER_DEAD", &dead.to_string());
                let ped_dead = world::is_dead(m, ped);
                dlog!(Info, "companion", "perschar: index {on} dead {dead} (the ped itself: dead {ped_dead}){}", if dead != ped_dead { ": they differ" } else { "" });
            }
        }
    }

    /// Calls the IDA-only `PERSCHAR` natives on the ped and logs what they
    /// give back. Asked for by hand only.
    fn probe(&mut self, m: &Mod) {
        let Some(f) = self.found else {
            dlog!(Info, "companion", "probe: no story ped found yet");
            m.notify("co-op: no story ped found to probe yet", 4000);
            return;
        };
        dlog!(Warn, "companion", "probe: calling IDA-only PERSCHAR natives on {} (a crash here is the answer)", f.ped);
        debug::flush();
        let r = call(m, n::_GET_PERSCHAR_INDEX_FROM_PED_INDEX, "_GET_PERSCHAR_INDEX_FROM_PED_INDEX", &Args::new().guid(f.ped));
        match r {
            Some(r) => {
                let g = r.guid();
                dlog!(Info, "companion", "probe: _GET_PERSCHAR_INDEX_FROM_PED_INDEX gave int {} / guid {g}", r.int());
                if g.is_some() {
                    debug::flush();
                    let valid = call(m, n::_IS_PERSISTENT_CHARACTER_VALID, "_IS_PERSISTENT_CHARACTER_VALID", &Args::new().guid(g));
                    dlog!(Info, "companion", "probe: _IS_PERSISTENT_CHARACTER_VALID on it: {:?}", valid.map(Result4::bool));
                }
            }
            None => dlog!(Info, "companion", "probe: _GET_PERSCHAR_INDEX_FROM_PED_INDEX did not run"),
        }
        m.notify("co-op: probed the story ped: see the log (companion)", 4000);
    }

    /// One frame of steering the taken-over ped after the guest.
    fn steer(&mut self, m: &Mod, ped: Guid, s: &PlayerState, now: Instant) -> Result<(), &'static str> {
        let (Some(at), Some(heading)) = (world::coords(m, ped), world::heading(m, ped)) else {
            return Err("its position could not be read");
        };
        let Some(t) = self.taken.as_mut() else { return Ok(()) };
        let gap = world::flat_distance(at, Vector3::new(s.pos[0], s.pos[1], s.pos[2]));
        t.drift_max = t.drift_max.max(gap);
        if t.drift_logged.is_none_or(|w| now.saturating_duration_since(w) >= Duration::from_secs(5)) {
            t.drift_logged = Some(now);
            dlog!(Debug, "companion", "drift: furthest {:.1} m from them in the last 5 s ({:.1} m now)", t.drift_max, gap);
            self.drift_max = self.drift_max.max(t.drift_max);
            t.drift_max = 0.0;
        }
        // The weapon in their hand, if the ped has it (none is given).
        let want = if s.weapon == 0 { world::UNARMED } else { s.weapon };
        if t.weapon != want {
            t.weapon = want;
            world::equip(m, ped, want, false);
        }
        // Seen and heard here; what they hit is dealt by the crowd's hits.
        if let Some(aim) = s.aim.filter(|_| s.shots > 0) {
            for _ in 0..s.shots.min(partner::MAX_SHOTS) {
                world::shoot(m, ped, Vector3::new(aim[0], aim[1], aim[2]), t.weapon);
            }
        }
        let started = |flag: u16| s.has(flag) && t.prev_flags & flag == 0;
        let order = partner::foot_order(at, heading, s);
        let (climb, jump) = (started(flags::CLIMBING), started(flags::JUMPING));
        t.prev_flags = s.flags;
        if !matches!(order, Step::Snap { .. }) {
            if (climb && world::climb(m, ped)) || (jump && world::jump(m, ped)) {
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
        self.orders += 1;
        match order {
            Step::Snap { at: to, heading } => {
                self.snaps += 1;
                t.snaps.retain(|w| now.saturating_duration_since(*w) <= SNAP_WINDOW);
                t.snaps.push(now);
                if t.snaps.len() as u32 >= SNAPS_TO_LOSE && gap > LOSE_M {
                    return Err("the mission keeps putting it back");
                }
                dlog!(Debug, "companion", "snap: it was {gap:.1} m from them; placed at {}", debug::v(to));
                world::stop(m, ped);
                world::place(m, ped, to, heading);
            }
            Step::Go { to, speed, heading } => {
                world::go_to(m, ped, to, speed, heading);
            }
            Step::Aim { to, at: aim, speed } => {
                let near = if to.z > at.z + 1.0 { 0.0 } else { 0.5 };
                world::go_aiming(m, ped, to, aim, speed, near);
            }
            Step::Turn(h) => world::set_heading(m, ped, h),
            Step::Hold => {}
        }
        t.last_order = Some((now, order));
        Ok(())
    }

    /// The story gave the steered ped something to do: a walk is the
    /// player's, who keeps the ped; anything else is its own, and it is let
    /// go with that in place. Whether it is still theirs.
    #[allow(clippy::too_many_arguments)]
    fn hand_over(&mut self, m: &Mod, f: &Frame, ped: Guid, at: [f32; 3], s: &PlayerState, given: orders::Given, now: Instant) -> bool {
        let task = n::name_of(given.task).map_or_else(|| format!("{:016x}", given.task), str::to_owned);
        let back = |o: &Order| self.walked_out && self.last_spot.is_some_and(|spot| o.walk.same_spot(spot));
        if let Some(company) = given.company.filter(|c| c.kind != Kind::Fight || self.enemies_shown) {
            orders::stand_for(Some(company.status()));
            world::ease_off(m, ped);
            if let Some(t) = self.taken.as_mut() {
                t.last_order = None;
            }
            self.errand = None;
            if self.keeping.as_ref().is_none_or(|k| (k.company.with, k.company.kind) != (company.with, company.kind)) {
                dlog!(Info, "companion", "always: a game script told the steered ped {ped} to {} {} ({task}): left to {}", match company.kind { Kind::GoTo(_) => "go to", Kind::Stay => "stay with", Kind::Fight => "fight" }, company.with, f.partner.name);
                self.keeping = Some(Keeping { company, since: now, far_since: None });
            }
            return true;
        }
        self.keeping = None;
        let boards = given.task == n::TASK_ENTER_VEHICLE;
        let order = Order::new(given, at).filter(|o| back(o) || !o.walk.done(s.pos));
        let out = order.as_ref().is_some_and(back);
        let Some(order) = order else {
            dlog!(Info, "companion", "always: a game script gave the steered ped {ped} a task ({task}): the story has it back");
            // It stands at the door for a moment, waiting for nobody.
            self.boards_until = boards.then(|| now + BOARDS_FOR);
            self.errand = None;
            self.free_since = None;
            self.looked = None;
            self.let_go_in(m, "the story gave it a task", true);
            return false;
        };
        orders::stand_for(Some(order.status()));
        // It has set off by itself: it is stopped, and steered again.
        world::ease_off(m, ped);
        if let Some(t) = self.taken.as_mut() {
            t.last_order = None;
        }
        if let Some(e) = self.errand.as_mut().filter(|e| e.order.walk.same_spot(order.walk.to)) {
            e.order = order;
            e.again += 1;
            return true;
        }
        if out {
            dlog!(Info, "companion", "always: the story wants the ped {ped} back at {}, which {} walked out of: it goes when they do", debug::a3(order.walk.to), f.partner.name);
            self.errand = Some(Errand { out: Some(false), ..Errand::new(order, s.pos, now) });
            return true;
        }
        self.errands_given += 1;
        dlog!(Info, "companion", "always: a game script told the steered ped {ped} to walk to {} ({task}: {}; within {:.2} m): handed to {} as a spot", debug::a3(order.walk.to), order.describe(), order.walk.near, f.partner.name);
        m.notify(&format!("co-op: the story wants {} over there (they were shown where)", f.partner.name), 4000);
        self.errand = Some(Errand::new(order, s.pos, now));
        true
    }

    fn host_step(&mut self, m: &Mod, f: &Frame) {
        let now = Instant::now();
        self.drill_step(m, f);
        if self.perschar_mode != f.settings.companion_perschar {
            self.perschar_mode = f.settings.companion_perschar;
            dlog!(Info, "companion", "companion_perschar {}", self.perschar_mode.word());
        }
        let (Some(me), Some(them)) = (f.me, f.them) else {
            self.let_go(m, "no state from them");
            return;
        };
        if f.partner.state_age.is_some_and(|a| a > Duration::from_secs(2)) {
            self.let_go(m, "their state is old");
            return;
        }
        if !f.local_scene
            && let Some(at) = world::coords(m, me)
        {
            self.start.stood([at.x, at.y, at.z], now);
        }
        let Some(model) = self.target(m, f, me, them, now) else {
            self.forget(m, "you play the same character");
            return;
        };
        // The ped found before: not the stand-in, the right model, and
        // (checked now and then, or every frame while taken) still there
        // and alive?
        if let Some(found) = self.found {
            let check = self.taken.is_some()
                || self.checked.is_none_or(|t| now.saturating_duration_since(t) >= CHECK_EVERY);
            if check {
                self.checked = Some(now);
            }
            let why = if Some(found.ped) == f.stand_in {
                Some("it is the mod's own stand-in")
            } else if found.model != model {
                Some("they play another character now")
            } else if !check {
                None
            } else if !world::exists(m, found.ped) {
                Some("it is gone")
            } else if world::is_dead(m, found.ped) {
                Some("it died")
            } else {
                None
            };
            if let Some(why) = why {
                self.forget(m, why);
            }
        }
        let Some(found) = self.found else {
            self.search(m, f, me, model, now);
            return;
        };
        if self.probe_now {
            self.probe_now = false;
            self.probe(m);
        }
        self.perschar_round(m, found, now);
        if self.taken.is_none() {
            self.look(m, found.ped, me, now);
            self.ask_waits(m, found.ped, now);
        }
        if !self.mode.drives() {
            self.let_go(m, "take-over turned off");
            return;
        }
        // Where they are now, not when the state left.
        let age = f.partner.state_age.unwrap_or_default().as_secs_f32();
        let s = partner::predicted(them, (age + partner::SAMPLE_DELAY_S).min(partner::PREDICT_MAX_S));
        let Some(at) = world::coords(m, found.ped) else { return };
        let gap = world::flat_distance(at, Vector3::new(s.pos[0], s.pos[1], s.pos[2]));
        let taken = self.taken.is_some();
        if taken || !self.theirs_already() {
            self.join = Join::default();
        } else {
            let start = self.start.spot().unwrap_or([at.x, at.y, at.z]);
            let from_start = world::flat_distance(vec3(start), vec3(s.pos));
            if let Some(to) = self.join.step(now, crate::missions::in_mission(), f.local_scene, s.scene, from_start, gap) {
                self.asked = Some(now);
                let pos = if to == JoinAt::Start { start } else { [at.x, at.y, at.z] };
                let sent = f.session.send_ask(Ask::BringYou { pos, story: true });
                let what = if to == JoinAt::Start { "the mission's start, as its cutscene plays" } else { "the story's ped, now the cutscene is over" };
                dlog!(Info, "companion", "joining the mission: {} asked to come to {what}, at {} ({})", f.partner.name, debug::a3(pos), match sent {
                    Some(id) => format!("ask #{id}"),
                    None => "not sent".into(),
                });
            }
        }
        // The passenger seat of this player's car the ped is in.
        let car = world::vehicle_of(m, found.ped);
        self.seat = car.filter(|c| world::vehicle_of(m, me) == Some(*c)).and_then(|c| world::seat_of(m, found.ped, c)).filter(|s| *s >= 0);
        self.in_car = car.is_some();
        let seated = self.seat.is_some() && s.vehicle.is_some();
        // Always mode: when a game script gives the steered ped a task, the
        // story wants it back. It is let go with that task left in place,
        // and taken over again once it stands waiting.
        if self.mode == Mode::Always {
            if self.tasks_watched.is_none() && crate::host::active() {
                let (watched, of) = orders::watch();
                self.tasks_watched = Some(watched);
                dlog!(Info, "companion", "always: watching {watched} of {of} task natives for what the story tells its ped");
            }
            self.nav_sample(m);
            orders::steer(taken.then_some(found.ped));
            if let Some(given) = orders::given().filter(|_| taken)
                && !self.hand_over(m, f, found.ped, [at.x, at.y, at.z], &s, given, now)
            {
                return;
            }
        } else {
            orders::steer(None);
        }
        let speed = (s.vel[0].powi(2) + s.vel[1].powi(2)).sqrt();
        if let Some(why) = self.errand.as_mut().and_then(|e| e.over(s.pos, [at.x, at.y, at.z], speed, now)) {
            if why == GOT_THERE {
                self.errands_done += 1;
            }
            self.free_since = None;
            self.looked = None;
            self.let_go(m, why);
            return;
        }
        if let Some(k) = self.keeping.as_mut() {
            let gap = world::coords(m, k.company.with).map_or(0.0, |w| world::flat_distance(w, Vector3::new(s.pos[0], s.pos[1], s.pos[2])));
            if let Some(why) = k.over(gap, s.shots > 0 || s.has(flags::AIMING), now) {
                self.free_since = None;
                self.looked = None;
                self.let_go(m, why);
                return;
            }
        }
        // Always mode: a ped the story is moving is left to it, and taken
        // over once it has stood waiting for a moment.
        if self.in_car {
            self.boards_until = None;
        }
        if !taken && self.boards_until.is_some_and(|t| now < t) {
            return;
        }
        let walks_out = !taken && speed >= MOVES_MPS && self.posing_since.is_some_and(|t| now.saturating_duration_since(t) >= POSE_FOR);
        if !taken && self.mode == Mode::Always && !walks_out && !seated && !self.free_since.is_some_and(|t| now.saturating_duration_since(t) >= FREE_FOR) {
            if self.busy_said.is_none_or(|t| now.saturating_duration_since(t) >= LOOK_SAY_EVERY) {
                self.busy_said = Some(now);
                dlog!(Info, "companion", "always: the story is busy with its ped {}: not taken over yet", found.ped);
            }
            return;
        }
        if !taken && self.in_car && !seated {
            // It sits in a car they are not in yet (see `obey`).
            return;
        }
        if let Some(why) = hold_back(&s, f.local_scene, if !taken && crate::missions::both() { 0.0 } else { gap }, taken, seated) {
            self.let_go_in(m, why, s.scene || f.local_scene);
            if why == NOT_BESIDE && self.theirs_already() && self.asked.is_none_or(|t| now.saturating_duration_since(t) >= ASK_EVERY) {
                self.asked = Some(now);
                let sent = f.session.send_ask(Ask::BringYou { pos: [at.x, at.y, at.z], story: true });
                dlog!(Info, "companion", "always: {} is {gap:.1} m from the story's ped {}: asked to come to it at {} ({})", f.partner.name, found.ped, debug::v(at), match sent {
                    Some(id) => format!("ask #{id}"),
                    None => "not sent".into(),
                });
            }
            return;
        }
        self.asked = None;
        if !taken {
            if self.not_before.is_some_and(|t| now < t) {
                return;
            }
            self.takes += 1;
            self.walked_out = walks_out;
            if walks_out {
                dlog!(Info, "companion", "always: {} walked out of the pose the story's ped was holding", f.partner.name);
            }
            let weapon_before = world::weapon(m, found.ped);
            world::block_events(m, found.ped, true);
            if !self.in_car {
                world::ease_off(m, found.ped);
            }
            self.taken = Some(Taken {
                rode: false,
                since: now,
                last_order: None,
                prev_flags: s.flags,
                airborne_until: None,
                weapon: weapon_before,
                weapon_before,
                snaps: Vec::new(),
                drift_max: 0.0,
                drift_logged: None,
            });
            dlog!(
                Info,
                "companion",
                "{} took over the story's ped {} ({gap:.1} m from it; found {:.0} s ago; in a mission {})",
                f.partner.name,
                found.ped,
                found.since.elapsed().as_secs_f32(),
                crate::missions::in_mission()
            );
            self.marks.push(format!("companion: {} took over the story's ped", f.partner.name));
        }
        if let Some(t) = self.taken.as_mut() {
            if s.vehicle.is_some() {
                // Seated by partner.rs, as a stand-in would be.
                t.rode = true;
                t.last_order = None;
                return;
            }
            if std::mem::take(&mut t.rode) {
                t.airborne_until = Some(now + partner::AIRBORNE);
            }
        }
        if let Err(why) = self.steer(m, found.ped, &s, now) {
            self.let_go(m, why);
        }
    }

    fn status(&self) -> String {
        format!(
            "mode {}; {}; {}; {}",
            self.mode.word(),
            match (self.found, &self.taken) {
                (Some(f), Some(t)) => format!("steering {} for {:.0} s", f.ped, t.since.elapsed().as_secs_f32()),
                (Some(f), None) => format!("found {} ({:.0} s ago)", f.ped, f.since.elapsed().as_secs_f32()),
                _ => "none found".into(),
            },
            self.telemetry(),
            if self.perschar_mode == Perschar::Off { "perschar off (setting)".into() } else { self.perschar.status() }
        )
    }

    /// The counts, for the status and the session summary.
    fn telemetry(&self) -> String {
        telemetry_line(self.finds, self.takes, self.orders, self.snaps, &self.let_go_why, self.drift_max)
    }
}

/// The companion's counts in one line: finds, take-overs, why it was let
/// go (most common first), the furthest the ped strayed from the guest.
fn telemetry_line(finds: u32, takes: u32, orders: u64, snaps: u64, why: &BTreeMap<&'static str, u32>, drift_max: f32) -> String {
    let mut reasons: Vec<(&str, u32)> = why.iter().map(|(w, n)| (*w, *n)).collect();
    reasons.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let let_goes: u32 = reasons.iter().map(|r| r.1).sum();
    let reasons = if reasons.is_empty() {
        String::new()
    } else {
        format!(" ({})", reasons.iter().map(|(w, n)| format!("{w} x{n}")).collect::<Vec<_>>().join(", "))
    };
    let drift = if takes > 0 { format!(", drifted up to {drift_max:.1} m") } else { String::new() };
    format!("{finds} found, {takes} take-overs, {let_goes} let-goes{reasons}, {orders} orders, {snaps} snaps{drift}")
}

fn call(m: &Mod, hash: u64, name: &'static str, args: &Args) -> Option<Result4> {
    let r = m.call(hash, args);
    debug::native(name, r.is_some());
    r
}

fn vec3(p: [f32; 3]) -> Vector3 {
    Vector3::new(p[0], p[1], p[2])
}

/// The game's own objective colours, read off its screen: the words, and
/// the thing to go to.
const PLAIN: u32 = 0xFFFF_FFFF;
const TARGET: u32 = 0xF582_ABFF;
/// The marked spot, shown where it is.
const SPOT: u32 = TARGET;

/// What the host's story wants of the guest's character, in the game's own
/// words for it: `(text, whether it is the target)` one after the other.
fn story_words(story: &StoryPed, me: [f32; 3], host: &str) -> Vec<(String, bool)> {
    let words = |plain: &str, target: &str| vec![(plain.to_owned(), false), (target.to_owned(), true)];
    match story {
        StoryPed::Wanted { to, .. } if (to[0] - me[0]).hypot(to[1] - me[1]) < THERE_M => vec![("Wait here".into(), false)],
        StoryPed::Wanted { .. } => words("Go to the ", "marked spot"),
        StoryPed::Stay { .. } => words("Stay with ", host),
        StoryPed::Fight { .. } => words("Take out the ", "enemies"),
        StoryPed::Rides { .. } => words("Get in ", &format!("{host}'s car")),
        StoryPed::Out { .. } => vec![("Get out of the car".into(), false)],
        StoryPed::Acts { .. } | StoryPed::Theirs { .. } | StoryPed::Other => Vec::new(),
    }
}

impl Feature for Companion {
    fn name(&self) -> &'static str {
        "companion"
    }

    fn step(&mut self, m: &Mod, f: &Frame) -> Option<(String, bool)> {
        if !f.hosting || self.mode == Mode::Off {
            if self.found.is_some() {
                self.forget(m, if f.hosting { "turned off" } else { "not hosting" });
            }
            self.story = None;
            if f.hosting {
                return None;
            }
            // Only as the player agreed: else it is an objective to follow.
            if f.joins {
                self.obey(m, f);
            } else {
                self.obeying = None;
            }
            self.show_objective(m, f);
            return None;
        }
        self.host_step(m, f);
        self.story = self.found.filter(|_| self.theirs_already()).and_then(|found| world::coords(m, found.ped)).map(|at| {
            let at = [at.x, at.y, at.z];
            match (&self.taken, &self.errand, &self.keeping) {
                (None, ..) => match (self.seat, f.them.is_some_and(|t| t.vehicle.is_some())) {
                    (Some(seat), false) => StoryPed::Rides { at, seat },
                    (_, true) if !self.in_car => StoryPed::Out { at },
                    _ => StoryPed::Acts { at },
                },
                (Some(_), Some(e), _) if e.out.is_none() => StoryPed::Wanted { at, to: e.order.walk.to },
                (Some(_), _, Some(k)) if k.company.kind == Kind::Fight => StoryPed::Fight { at },
                (Some(_), _, Some(_)) => StoryPed::Stay { at },
                _ => StoryPed::Theirs { at },
            }
        });
        self.taken
            .as_ref()
            .map(|_| (format!("{} steers the story's ped of their character", f.partner.name), false))
    }

    fn menu(&mut self, ui: &mut Ui, connected: bool) {
        ui.submenu("Story companion (experimental)", |ui| {
            let mut i = self.mode.index();
            if ui.choice("On the host", &mut i, &MODES) {
                self.mode = Mode::from_index(i);
                dlog!(Info, "companion", "mode {}", self.mode.word());
            }
            ui.info("State", self.status());
            ui.info("PERSCHAR lookup (Settings)", self.perschar_mode.word());
            if connected && ui.button("Probe the story ped (IDA-only natives, may crash)") {
                self.probe_now = true;
            }
        });
    }

    fn command(&mut self, words: &[&str]) -> Option<Result<String, String>> {
        let (first, rest) = words.split_first()?;
        if !first.eq_ignore_ascii_case("companion") {
            return None;
        }
        let rest: Vec<String> = rest.iter().map(|w| w.to_ascii_lowercase()).collect();
        Some(match rest.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            [] | ["status"] => Ok(self.status()),
            [w @ ("off" | "watch" | "drive" | "always")] => {
                self.mode = match *w {
                    "off" => Mode::Off,
                    "drive" => Mode::Drive,
                    "always" => Mode::Always,
                    _ => Mode::Watch,
                };
                dlog!(Info, "companion", "mode {}", self.mode.word());
                Ok(format!("story companion: {}", self.mode.word()))
            }
            ["drill"] => {
                self.drill_want = Some(Drill::Spawn);
                Ok("drill: a ped of your partner's character is made in front of you, as a mission's would be (hosting, companion always)".into())
            }
            ["drill", "walk"] => {
                self.drill_want = Some(Drill::Walk(8.0));
                Ok("drill: the ped is given a walk, as a script would".into())
            }
            ["drill", "walk", by] => match by.parse::<f32>() {
                Ok(by) if by.is_finite() && by.abs() <= 100.0 => {
                    self.drill_want = Some(Drill::Walk(by));
                    Ok(format!("drill: the ped is given a walk of {by} m, as a script would"))
                }
                _ => Err("drill walk [metres, up to 100]".into()),
            },
            ["drill", "sequence"] => {
                self.drill_want = Some(Drill::Sequence(8.0));
                Ok("drill: the ped is given a walk of 8 m and then something to do, as a script would".into())
            }
            ["drill", "me", x, y, z] => match (x.parse::<f32>(), y.parse::<f32>(), z.parse::<f32>()) {
                (Ok(x), Ok(y), Ok(z)) if [x, y, z].iter().all(|v| v.is_finite()) => {
                    self.drill_want = Some(Drill::Me([x, y, z]));
                    Ok(format!("drill: your own ped runs to ({x}, {y}, {z})"))
                }
                _ => Err("drill me X Y Z".into()),
            },
            ["drill", "act"] => {
                self.drill_want = Some(Drill::Act);
                Ok("drill: the ped is given a task that is not a walk, as a script would".into())
            }
            ["drill", how @ ("follow" | "go")] => {
                self.drill_want = Some(Drill::Company(*how == "follow"));
                Ok("drill: the ped is told to come with you, as a script would".into())
            }
            ["drill", "fight"] => {
                self.drill_want = Some(Drill::Fight);
                Ok("drill: the ped is told to fight, as a script would".into())
            }
            ["drill", "car"] => {
                self.drill_want = Some(Drill::Car);
                Ok("drill: you are put at the wheel of the nearest car".into())
            }
            ["drill", how @ ("in" | "out")] => {
                self.drill_want = Some(Drill::Ride(*how == "in"));
                Ok("drill: the ped is told into or out of your car, as a script would".into())
            }
            ["drill", "end"] => {
                self.drill_want = Some(Drill::End);
                Ok("drill: over".into())
            }
            ["probe"] => {
                self.probe_now = true;
                Ok("probing the story ped at the next frame (IDA-only natives: save first)".into())
            }
            _ => Err("mod coop companion [status | off | watch | drive | always | probe | drill [walk [m] | sequence | act | follow | go | fight | car | in | out | me X Y Z | end]]".into()),
        })
    }

    fn idle(&mut self, m: &Mod, _me: Option<Guid>) {
        if self.found.is_some() {
            self.forget(m, "not connected to them");
        }
    }

    fn reset(&mut self, m: &Mod, _me: Option<Guid>) {
        self.story = None;
        if let Some(b) = self.marked.take().and_then(|(_, b)| b) {
            world::remove_blip(m, b);
        }
        self.forget(m, "the session ended");
        self.join = Join::default();
        self.start = Start::default();
        self.looked_for = None;
        self.told_same = false;
        self.target = None;
        self.checked = None;
        self.marks.clear();
    }

    fn natives(&self) -> &'static [(&'static str, u64)] {
        NATIVES
    }

    fn experimental(&self) -> bool {
        true
    }

    fn kept(&self) -> Vec<(&'static str, String)> {
        vec![("companion", self.mode.word().to_owned())]
    }

    fn restore(&mut self, key: &str, value: &str) {
        if key == "companion" {
            self.mode = match value {
                "watch" => Mode::Watch,
                "drive" => Mode::Drive,
                "always" => Mode::Always,
                _ => Mode::Off,
            };
        }
    }

    fn describe(&self) -> String {
        self.status()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use coop_net::Vehicle;

    fn standing() -> PlayerState {
        PlayerState::default()
    }

    #[test]
    fn a_ped_is_free_when_it_stands_with_no_sequence() {
        let waiting = [Some(1), Some(1), Some(0), Some(0), Some(-1)];
        assert!(is_free(&waiting));
        // As the story walked her to the door.
        assert!(!is_free(&[Some(0), Some(0), Some(1), Some(0), Some(-1)]));
        // In a sequence, holding a pose: not free, but in one place.
        let posing = [Some(1), Some(1), Some(0), Some(0), Some(0)];
        assert!(!is_free(&posing) && in_place(&posing));
        // As a ped stood that had not moved since it was made (the drill).
        assert!(is_free(&[Some(0), Some(1), Some(0), Some(0), Some(-1)]));
        assert!(!is_free(&[None; 5]) && !in_place(&[None; 5]));
    }

    #[test]
    fn a_look_reads_as_one_line_and_compares_by_what_was_seen() {
        let a = Look { speed: "0.0".into(), answers: [Some(1), Some(1), Some(0), Some(0), None], tasks: vec![14, 16] };
        assert_eq!(a.line(), "speed 0.0 m/s; stopped 1, still 1, walking 0, running 0, sequence ?; tasks [14, 16]");
        let mut b = a.clone();
        assert_eq!(a, b);
        b.tasks.push(35);
        assert_ne!(a, b);
    }

    #[test]
    fn always_is_a_mode_that_drives_and_is_kept() {
        assert!(Mode::Always.drives() && Mode::Drive.drives());
        assert!(!Mode::Watch.drives() && !Mode::Off.drives());
        for mode in [Mode::Off, Mode::Watch, Mode::Drive, Mode::Always] {
            assert_eq!(Mode::from_index(mode.index()), mode);
        }
        let mut c = Companion::default();
        assert!(c.command(&["companion", "always"]).unwrap().is_ok());
        assert_eq!(c.mode, Mode::Always);
        let kept = c.kept();
        let mut d = Companion::default();
        d.restore(kept[0].0, &kept[0].1);
        assert_eq!(d.mode, Mode::Always);
        // Nothing is found yet: the stand-in stays.
        assert!(!c.stand_aside());
    }

    #[test]
    fn taking_over_needs_them_beside_it_on_foot_and_no_scene() {
        let s = standing();
        assert_eq!(hold_back(&s, false, 2.0, false, false), None);
        assert!(hold_back(&s, false, TAKE_M + 1.0, false, false).is_some());
        // Once taken, distance alone does not let go (snaps handle it).
        assert_eq!(hold_back(&s, false, 30.0, true, false), None);
        assert!(hold_back(&s, true, 1.0, true, false).is_some());
        let s = PlayerState { scene: true, ..standing() };
        assert!(hold_back(&s, false, 1.0, true, false).is_some());
        let s = PlayerState { vehicle: Some(Vehicle::default()), ..standing() };
        assert!(hold_back(&s, false, 1.0, false, false).is_some());
        // The ped sits in a car with them, or both sit in this player's.
        assert_eq!(hold_back(&s, false, 1.0, true, false), None);
        assert_eq!(hold_back(&s, false, TAKE_M + 10.0, false, true), None);
        let s = PlayerState { flags: flags::DOWNED, ..standing() };
        assert!(hold_back(&s, false, 1.0, true, false).is_some());
    }

    #[test]
    fn modes_round_trip_through_the_menu() {
        for m in [Mode::Off, Mode::Watch, Mode::Drive] {
            assert_eq!(Mode::from_index(m.index()), m);
        }
        assert_eq!(Mode::default(), Mode::Off, "off until switched on (experimental)");
    }

    #[test]
    fn perschar_answers_are_judged() {
        assert_eq!(sane_bool(0), Some(false));
        assert_eq!(sane_bool(1), Some(true));
        assert_eq!(sane_bool(0xdead_0000_0001), Some(true), "the high half is not looked at");
        assert_eq!(sane_bool(2), None);
        assert!(judge_bool("X", None).is_err());
        assert!(judge_bool("X", Some(Result4([7, 0, 0, 0]))).is_err());
        assert_eq!(judge_bool("X", Some(Result4([1, 0, 0, 0]))), Ok(true));
        assert!(judge_handle("X", None).is_err());
        assert_eq!(judge_handle("X", Some(Result4::default())), Ok(None));
        assert_eq!(judge_handle("X", Some(Result4([3, 4, 0, 0]))), Ok(Some(Guid { low: 3, high: 4 })));
        assert!(model_matches(world::LUCIA, world::LUCIA));
        assert!(model_matches(world::LUCIA as u32 as u64, world::LUCIA));
        assert!(!model_matches(0, world::LUCIA));
        assert!(!model_matches(world::JASON, world::LUCIA));
    }

    #[test]
    fn perschar_indexes_round_trip_through_the_file() {
        let g = Guid { low: 0x1234, high: 0xabcd };
        assert_eq!(parse_handle(&handle_text(g)), Some(g));
        assert_eq!(parse_handle("0:0"), None);
        assert_eq!(parse_handle("nope"), None);
        for p in Perschar::ALL {
            assert_eq!(Perschar::parse(p.word()), Some(p));
        }
        assert_eq!(Perschar::parse("USE"), Some(Perschar::Use));
        assert_eq!(Perschar::parse("crash"), None);
        assert_eq!(Perschar::default(), Perschar::Off);
    }

    #[test]
    fn telemetry_counts_let_go_reasons() {
        let mut why = BTreeMap::new();
        assert_eq!(telemetry_line(0, 0, 0, 0, &why, 0.0), "0 found, 0 take-overs, 0 let-goes, 0 orders, 0 snaps");
        why.insert("a cutscene or fade", 1);
        why.insert("they are in a vehicle", 3);
        assert_eq!(
            telemetry_line(2, 4, 90, 5, &why, 7.25),
            "2 found, 4 take-overs, 4 let-goes (they are in a vehicle x3, a cutscene or fade x1), 90 orders, 5 snaps, drifted up to 7.2 m"
        );
    }

    #[test]
    fn commands_set_the_mode() {
        let mut c = Companion::default();
        assert!(c.command(&["companion", "DRIVE"]).unwrap().is_ok());
        assert_eq!(c.mode, Mode::Drive);
        assert!(c.command(&["companion", "maybe"]).unwrap().is_err());
        assert!(c.command(&["follow"]).is_none());
    }

    #[test]
    fn the_guest_is_told_what_the_story_wants() {
        let line = |s: StoryPed| story_words(&s, [0.0; 3], "Jason").into_iter().map(|w| w.0).collect::<String>();
        let at = [0.0; 3];
        assert_eq!(line(StoryPed::Wanted { at, to: [0.0, 23.0, 0.0] }), "Go to the marked spot");
        assert_eq!(line(StoryPed::Wanted { at, to: [0.0, 1.0, 0.0] }), "Wait here");
        assert_eq!(line(StoryPed::Stay { at }), "Stay with Jason");
        assert_eq!(line(StoryPed::Rides { at, seat: 0 }), "Get in Jason's car");
        assert_eq!(line(StoryPed::Theirs { at }), "");
        assert!(story_words(&StoryPed::Stay { at }, at, "Jason")[1].1, "whom to stay with is in the target's colour");
    }

    #[test]
    fn the_guest_is_brought_as_the_scene_plays_and_to_the_ped_after() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut j = Join::default();
        assert_eq!(j.step(at(0), false, true, false, 50.0, 50.0), Some(JoinAt::Start), "before the scene loads");
        assert_eq!(j.step(at(1200), false, true, false, 50.0, 50.0), None, "asked already");
        assert_eq!(j.step(at(2000), false, true, true, 2.0, 9.0), None, "in their own scene");
        assert_eq!(j.step(at(40_000), false, false, true, 2.0, 9.0), None, "not out of a running scene");
        assert_eq!(j.step(at(48_000), false, false, false, 2.0, 9.0), Some(JoinAt::Ped));
        assert_eq!(j.step(at(48_100), false, false, false, 2.0, 1.0), None);
        assert_eq!(j.step(at(90_000), false, false, false, 80.0, 80.0), None, "once with it, walking off is up to them");
    }

    #[test]
    fn a_scene_that_moves_the_player_does_not_move_the_start() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        // As it went on 2026-12-24.
        let mut s = Start::default();
        s.stood([-6837.56, 184.40, 12.69], at(0));
        s.stood([-6837.56, 184.40, 12.69], at(30));
        s.stood([-6836.93, 185.84, 12.70], at(60));
        assert_eq!(s.spot(), Some([-6837.56, 184.40, 12.69]));
        // A jump long before is where they are.
        for ms in (90..1500).step_by(30) {
            s.stood([-6836.93, 185.84, 12.70], at(ms));
        }
        assert_eq!(s.spot(), Some([-6836.93, 185.84, 12.70]));
        // Driving at 40 m/s is no jump.
        let mut s = Start::default();
        for i in 0..40u8 {
            s.stood([f32::from(i) * 1.2, 0.0, 0.0], at(u64::from(i) * 30));
        }
        assert_eq!(s.spot(), Some([39.0 * 1.2, 0.0, 0.0]));
    }

    #[test]
    fn in_a_mission_their_own_scene_gets_time_to_start() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut j = Join::default();
        assert_eq!(j.step(at(0), true, true, false, 9.0, 9.0), None);
        assert_eq!(j.step(at(3000), true, true, true, 9.0, 9.0), None, "it did");
        let mut j = Join::default();
        assert_eq!(j.step(at(0), true, true, false, 9.0, 9.0), None);
        assert_eq!(j.step(at(4000), true, true, false, 9.0, 9.0), Some(JoinAt::Start), "it did not");
    }

    #[test]
    fn the_guest_is_not_asked_over_forever() {
        let t = Instant::now();
        let mut j = Join::default();
        let asks = (0..100).filter(|&s| j.step(t + Duration::from_secs(s), false, true, false, 50.0, 50.0).is_some()).count();
        assert_eq!(asks, usize::from(JOIN_TRIES));
        let mut j = Join::default();
        assert!((0..100).all(|s| j.step(t + Duration::from_secs(s), false, false, false, 50.0, 50.0).is_none()), "no scene, no asking");
    }

    #[test]
    fn a_fight_is_theirs_while_they_fight() {
        let start = Instant::now();
        let after = |s: u64| start + Duration::from_secs(s);
        let company = orders::Company::fight();
        let mut k = Keeping { company, since: start, far_since: None };
        assert_eq!(k.over(100.0, true, after(0)), None);
        assert_eq!(k.over(1.0, false, after(1)), None);
        assert_eq!(k.over(1.0, true, after(20)), None);
        assert_eq!(k.over(1.0, false, after(21)), None);
        assert_eq!(k.over(1.0, false, after(41)), Some("they do not fight"));
    }

    #[test]
    fn a_walk_ends_by_arriving_or_by_not_going() {
        let t = Instant::now();
        let after = |s: u64| t + Duration::from_secs(s);
        let walk = |far: f32| {
            let mut raw = [0u32; 12];
            raw[0] = far.to_bits();
            raw[1] = 1.0f32.to_bits();
            raw[7] = 0.5f32.to_bits();
            let given = orders::Given { task: n::TASK_FOLLOW_NAV_MESH_TO_COORD, walk: Some(orders::RawWalk(raw)), sequence: None, company: None };
            Errand::new(Order::new(given, [0.0, 1.0, 0.0]).unwrap(), [0.0, 1.0, 0.0], t)
        };
        let mut e = walk(30.0);
        assert_eq!(e.over([10.0, 1.0, 0.0], [10.0, 1.0, 0.0], 3.0, after(15)), None);
        // Still coming nearer, so still going, long as it takes.
        assert_eq!(e.over([20.0, 1.0, 0.0], [20.0, 1.0, 0.0], 3.0, after(30)), None);
        // Past it at a run is not there; beside it and standing is.
        assert_eq!(e.over([29.5, 1.0, 0.0], [29.5, 1.0, 0.0], 5.0, after(31)), None);
        // They are there, the ped still on its way.
        assert_eq!(e.over([29.5, 1.0, 0.0], [24.0, 1.0, 0.0], 0.0, after(32)), None);
        assert_eq!(e.over([29.5, 1.0, 0.0], [29.5, 1.0, 0.0], 0.0, after(32)), Some(GOT_THERE));
        let mut e = walk(30.0);
        assert!(e.over([-5.0, 1.0, 0.0], [-5.0, 1.0, 0.0], 3.0, after(19)).is_none());
        assert!(e.over([-5.0, 1.0, 0.0], [-5.0, 1.0, 0.0], 3.0, after(20)).is_some_and(|w| w != GOT_THERE));
        // Walked out of what followed: it goes back only once they have.
        let mut e = Errand { out: Some(false), ..walk(30.0) };
        assert_eq!(e.over([30.0, 1.0, 0.0], [30.0, 1.0, 0.0], 0.0, after(60)), None);
        assert_eq!(e.over([10.0, 1.0, 0.0], [10.0, 1.0, 0.0], 0.0, after(120)), None);
        assert_eq!(e.over([30.0, 1.0, 0.0], [30.0, 1.0, 0.0], 0.0, after(121)), Some(GOT_THERE));
        let mut e = walk(30.0);
        e.again = INSISTS;
        assert!(e.over([0.0, 1.0, 0.0], [0.0, 1.0, 0.0], 0.0, after(1)).is_some());
    }
}
