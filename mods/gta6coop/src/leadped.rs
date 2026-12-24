//! The game's own Jason or Lucia as the stand-in's body (experiment).
//!
//! A ped made with `CREATE_PED` is the bare model: not the face, hair and
//! clothes the save gives that character. The game keeps each of them as a
//! *persistent character*, and its scripts get their ped in four steps,
//! followed here: claim the character for a script, look up the ped, spawn
//! it if there is none, look again.
//!
//! The character is borrowed, never deleted: it is sent away and released
//! when the stand-in goes. One the game already has out is taken as he
//! stands, unclaimed, and left there afterwards: a mission's script gives
//! him the parts it means for its player, so a second one made here leaves
//! it waiting for good (2026-12-24). One a script won't give up is left
//! alone, and the plain stand-in is used.
//!
//! What the claim natives do is read from the scripts' use of them, not
//! from names. Not yet played.

use std::time::{Duration, Instant};

use coop_net::Role;
use larp_mod_api::natives as n;
use larp_mod_api::{Args, Guid, Mod, Result4};

use crate::debug::dlog;
use crate::samelead::{PERSCHAR_BY_NAME, name_hash};
use crate::world;

/// (character, script thread, reason): whether that script holds them.
pub const IS_HELD: u64 = 0x9ad9_ecf1_f2c7_7eed;
/// (character, script thread, reason): claims them; false if refused.
pub const CLAIM: u64 = 0x57c3_23b6_cfb9_608f;
/// (character, script thread, reason, 0, 255): gives them up.
pub const RELEASE: u64 = 0x56f4_844d_f08d_fd65;
/// (character, thread out, reason out): who holds them, if anyone.
const WHO_HOLDS: u64 = 0xc50b_713d_7c40_3882;
const THREAD: u64 = 0x9410_969f_aaad_a3cb;
/// The reason scripts give most often. The lower wins: a claim is refused
/// while another script holds them for this one, as none is lower.
const REASON: i32 = 0;

/// How long the ped may take to turn up once asked for.
const TURN_UP: Duration = Duration::from_secs(5);
const LOOK_EVERY: Duration = Duration::from_secs(1);

fn call(m: &Mod, hash: u64, name: &'static str, args: &Args) -> Option<Result4> {
    let r = m.call(hash, args);
    crate::debug::native(name, r.is_some());
    r
}

/// What asking for the character came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Got {
    /// On their way: ask again next frame.
    Soon,
    Ped(Guid),
    /// Not to be had: use a plain stand-in.
    No,
}

/// A character claimed, and for which script thread.
#[derive(Clone, Copy, Debug)]
struct Claim {
    role: Role,
    index: Guid,
    thread: u64,
    since: Instant,
    ped: Option<Guid>,
    /// The game had them out: not claimed, and not sent away after.
    out: bool,
}

#[derive(Debug, Default)]
pub struct LeadPed {
    claim: Option<Claim>,
    looked: Option<Instant>,
}

impl LeadPed {
    /// Whether this ped is the borrowed character.
    pub fn is(&self, ped: Guid) -> bool {
        self.claim.is_some_and(|c| c.ped == Some(ped))
    }

    /// Asks for the character's ped, claiming them the first time.
    pub fn ask(&mut self, m: &Mod, role: Role) -> Got {
        if self.claim.is_some_and(|c| c.role != role) {
            self.give_back(m);
        }
        let claim = match self.claim {
            Some(c) => c,
            None => match claim(m, role) {
                Some(c) => *self.claim.insert(c),
                None => return Got::No,
            },
        };
        if let Some(ped) = ped_of(m, claim.index) {
            dlog!(Info, "leadped", "the game's own {} is here: {ped}, after {:.2} s", role.name(), claim.since.elapsed().as_secs_f32());
            self.claim = Some(Claim { ped: Some(ped), ..claim });
            return Got::Ped(ped);
        }
        if claim.since.elapsed() > TURN_UP {
            dlog!(Warn, "leadped", "the game's own {} did not turn up: a plain stand-in", role.name());
            self.give_back(m);
            return Got::No;
        }
        Got::Soon
    }

    /// While a plain stand-in is used: whether the game has its own out now.
    /// Looked for now and then.
    pub fn turned_up(&mut self, m: &Mod, role: Role, not: Guid) -> bool {
        if self.claim.is_some() || self.looked.is_some_and(|t| t.elapsed() < LOOK_EVERY) {
            return false;
        }
        self.looked = Some(Instant::now());
        let index = call(m, PERSCHAR_BY_NAME, "PERSCHAR_BY_NAME", &Args::new().int(name_hash(role))).map(|r| r.guid());
        index.filter(|i| i.is_some()).and_then(|i| ped_of(m, i)).is_some_and(|p| p != not)
    }

    /// Sends the character away and releases them. True if there was one.
    pub fn give_back(&mut self, m: &Mod) -> bool {
        let Some(c) = self.claim.take() else { return false };
        if let Some(ped) = c.ped.filter(|&p| world::exists(m, p)) {
            world::set_invincible(m, ped, false);
            world::set_visible(m, ped, true);
            world::set_collision(m, ped, true);
            world::stop(m, ped);
        }
        if c.out {
            dlog!(Info, "leadped", "the game's own {} is left where they are", c.role.name());
            return true;
        }
        // Only while the claim still stands: another script may have them.
        let held = asks(m, IS_HELD, "PERSCHAR_IS_HELD", &c.args());
        let mut released = false;
        if held {
            call(m, n::_FORCE_DESPAWN_PERSCHAR, "_FORCE_DESPAWN_PERSCHAR", &Args::new().guid(c.index));
            released = asks(m, RELEASE, "PERSCHAR_RELEASE", &c.args().int(0).int(255));
        }
        dlog!(Info, "leadped", "the game has its own {} back (still held: {held}, released: {released})", c.role.name());
        true
    }
}

impl Claim {
    fn args(&self) -> Args {
        Args::new().guid(self.index).u64(self.thread).int(REASON)
    }
}

fn asks(m: &Mod, hash: u64, name: &'static str, args: &Args) -> bool {
    call(m, hash, name, args).is_some_and(|r| r.bool())
}

fn ped_of(m: &Mod, index: Guid) -> Option<Guid> {
    let r = call(m, n::_GET_PERSCHAR_PED_INDEX, "_GET_PERSCHAR_PED_INDEX", &Args::new().guid(index))?;
    Some(r.guid()).filter(|&g| g.is_some() && world::exists(m, g))
}

/// Who holds the character, for the log.
fn holder(m: &Mod, index: Guid) -> String {
    let (mut thread, mut reason) = (0u64, 0u64);
    let args = Args::new().guid(index).u64(&raw mut thread as u64).u64(&raw mut reason as u64);
    match call(m, WHO_HOLDS, "PERSCHAR_WHO_HOLDS", &args) {
        Some(r) if r.bool() => format!("script thread {} for reason {}", thread as u32, reason as u8),
        Some(_) => "nobody".into(),
        None => "not known".into(),
    }
}

fn claim(m: &Mod, role: Role) -> Option<Claim> {
    let who = role.name();
    let index = call(m, PERSCHAR_BY_NAME, "PERSCHAR_BY_NAME", &Args::new().int(name_hash(role)))?.guid();
    if !index.is_some() {
        dlog!(Info, "leadped", "this save has no {who}: a plain stand-in");
        return None;
    }
    if let Some(ped) = ped_of(m, index) {
        dlog!(Info, "leadped", "the game has its own {who} out already ({ped}), held by {}: they are the stand-in", holder(m, index));
        return Some(Claim { role, index, thread: 0, since: Instant::now(), ped: Some(ped), out: true });
    }
    let thread = call(m, THREAD, "GET_ID_OF_THIS_THREAD", &Args::new())?.0[0];
    let claim = Claim { role, index, thread, since: Instant::now(), ped: None, out: false };
    let claimed = asks(m, CLAIM, "PERSCHAR_CLAIM", &claim.args());
    let held = asks(m, IS_HELD, "PERSCHAR_IS_HELD", &claim.args());
    dlog!(Info, "leadped", "claiming the game's own {who} for thread {thread:#x}: claimed {claimed}, held {held}; held by {}", holder(m, index));
    if !held {
        return None;
    }
    crate::debug::flush();
    call(m, n::_FORCE_SPAWN_PERSCHAR, "_FORCE_SPAWN_PERSCHAR", &Args::new().guid(index));
    Some(claim)
}
