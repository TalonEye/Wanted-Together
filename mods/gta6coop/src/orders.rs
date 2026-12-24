//! What the story's scripts tell the ped a player is steering to do, and
//! giving such an order back to the ped later.
//!
//! A script gives most of its orders as a sequence: it opens one, gives the
//! steps to nobody (a zero ped), closes it and has the ped perform it, very
//! often a walk first and then something only an actor can do. The steps
//! are noted as they are given, so a sequence that starts with a walk is
//! known for one when the ped is told to perform it.
//!
//! The walk is the player's to do ([`Order`]). Whatever becomes of that, the
//! ped is given the script's own order again at the end: from beside the
//! spot it walks the last bit exactly as the script wants and goes on with
//! the rest; from anywhere else it does the whole walk itself.
//!
//! Most scripts clear a sequence right after having it performed, so its
//! number is no good later. The game counts who uses each of its sequences;
//! [`Held`] is one more user.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use larp_mod_api::natives as n;
use larp_mod_api::{Args, Guid, Mod, Vector3};

use crate::debug::dlog;
use crate::host;

/// Further than this from the ped it is no walk for a player: the numbers
/// are not a walk's, or the story means to move it across the map.
const FAR_M: f32 = 300.0;
/// Nearer than this (or the script's own distance, if wider) the player is
/// there; the ped does the rest.
const THERE_M: f32 = 1.5;
/// "End on any heading".
const ANY_HEADING: f32 = 40000.0;

/// What `GET_SCRIPT_TASK_STATUS` calls the tasks asked about here.
pub const STATUS_ANIM_SCENE: i32 = 46;
pub const STATUS_WALK: i32 = 64;
pub const STATUS_GO_TO_ENTITY: i32 = 87;
/// None of those (only [`DOES_AS_TOLD`] is answered).
pub const STATUS_OTHER: i32 = -1;
pub const STATUS_SEQUENCE: i32 = 141;
/// Whether a ped is doing what a script told it (not named; so read from
/// how scripts use it: they give the order again when it says no).
const DOES_AS_TOLD: u64 = 0xb178_f8b7_600a_064d;

/// More natives by which scripts give a ped something to do, which have no
/// name (found by where they are and how scripts use them). The first is a
/// walk with the weapon raised.
const UNNAMED_TASKS: [u64; 14] = [
    0x1526_51b8_4d5e_9bbb,
    0xceef_b771_0129_3046,
    0xeea3_6fae_7fab_eb0a,
    0xf047_2bba_aad0_7d6d,
    0x3dde_cb70_38c2_6dbe,
    0x2cad_ef16_68b9_a779,
    0xe668_92de_eda3_d25f,
    0x11de_cfab_ea00_d8d0,
    0x1979_0927_da74_ab5d,
    0x0214_21d8_1c64_b00b,
    0x36b0_da52_31cf_e40b,
    0x4853_47f7_f773_2e64,
    0xd49f_6a56_cc71_810a,
    0x1379_a0b8_ed06_694c,
];

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- Walks ------------------------------------------------------------------

/// The start of the settings of `TASK_FOLLOW_NAV_MESH_TO_COORD`, as a script
/// handed them over.
///
/// The target is at the start by the scripts, 8 bytes in by the native's own
/// notes, so both are tried and the one that is a real spot near the ped is
/// taken. From there: the speed at +10h, the time allowed at +18h, how near
/// is there at +1Ch, the heading to end on at +24h.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RawWalk(pub [u32; 12]);

impl RawWalk {
    pub const STARTS: [usize; 2] = [0x0, 0x8];

    fn read(at: usize) -> Option<Self> {
        // SAFETY: checked readable for its size; plain numbers.
        (at != 0 && host::readable(at, size_of::<Self>())).then(|| unsafe { (at as *const Self).read_unaligned() })
    }

    pub fn floats(&self) -> [f32; 12] {
        self.0.map(f32::from_bits)
    }

    /// The walk, for a ped at `ped`, if it is one.
    pub fn walk(&self, ped: [f32; 3]) -> Option<Walk> {
        let f = self.floats();
        Self::STARTS.into_iter().map(|s| s / 4).find_map(|s| {
            let to = [f[s], f[s + 1], f[s + 2]];
            let real = to.iter().all(|c| c.is_finite() && c.abs() < 100_000.0) && to != [0.0; 3];
            if !real || distance(to, ped) > FAR_M {
                return None;
            }
            let within = |v: f32, r: std::ops::Range<f32>, or: f32| if r.contains(&v) { v } else { or };
            Some(Walk {
                to,
                speed: within(f[s + 4], 0.1..4.0, 1.0),
                near: within(f[s + 7], 0.01..50.0, 0.25),
                heading: within(f[s + 9], -7.0..7.0, ANY_HEADING),
            })
        })
    }
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    a.iter().zip(b).map(|(a, b)| (a - b).powi(2)).sum::<f32>().sqrt()
}

/// Somewhere the story told its ped to walk to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Walk {
    pub to: [f32; 3],
    /// 1 walk, 2 run, 3 sprint.
    pub speed: f32,
    /// How near the script wants the ped.
    pub near: f32,
    /// The heading to end on, in radians ([`ANY_HEADING`]: any).
    pub heading: f32,
}

impl Walk {
    /// How near a player has to come.
    pub fn there(&self) -> f32 {
        self.near.max(THERE_M)
    }

    pub fn flat_distance(&self, at: [f32; 3]) -> f32 {
        ((self.to[0] - at[0]).powi(2) + (self.to[1] - at[1]).powi(2)).sqrt()
    }

    /// Whether a player standing at `at` is there.
    pub fn done(&self, at: [f32; 3]) -> bool {
        self.flat_distance(at) <= self.there() && (self.to[2] - at[2]).abs() <= 3.0
    }

    pub fn same_spot(&self, to: [f32; 3]) -> bool {
        distance(self.to, to) <= 1.0
    }
}

/// The settings `TASK_FOLLOW_NAV_MESH_TO_COORD` takes, as the native's notes
/// have them: they start 8 bytes past a 16-byte boundary, with the target
/// at +8, the speed at +18h, the time allowed at +20h, how near counts as
/// there at +24h and the heading to end on at +2Ch.
#[repr(C, align(16))]
pub struct NavSettings([u8; 0x90]);

impl NavSettings {
    const START: usize = 8;

    pub fn of(w: &Walk) -> Self {
        let mut s = NavSettings([0; 0x90]);
        let mut put = |at: usize, v: [u8; 4]| s.0[Self::START + at..Self::START + at + 4].copy_from_slice(&v);
        put(0x08, w.to[0].to_le_bytes());
        put(0x0c, w.to[1].to_le_bytes());
        put(0x10, w.to[2].to_le_bytes());
        put(0x18, w.speed.to_le_bytes());
        put(0x20, 60000i32.to_le_bytes());
        put(0x24, w.near.to_le_bytes());
        put(0x2c, w.heading.to_le_bytes());
        s
    }

    pub fn to(to: Vector3, speed: f32) -> Self {
        Self::of(&Walk { to: [to.x, to.y, to.z], speed, near: 0.25, heading: ANY_HEADING })
    }

    pub fn pointer(&mut self) -> *mut u8 {
        // SAFETY: inside the buffer.
        unsafe { self.0.as_mut_ptr().add(Self::START) }
    }
}

// ---- Sequences --------------------------------------------------------------

/// The game's own functions for its sequences, by their place in its code,
/// with the bytes they start with.
mod inner {
    /// `u32 (id)`: the slot of a sequence, or -1.
    pub const SLOT_OF: (usize, &[u8]) = (0x5b2_6f20, &[0x56, 0x48, 0x83, 0xec, 0x20, 0x89, 0xce]);
    /// `(slot*)`: one more user.
    pub const USE: (usize, &[u8]) = (0x5b2_71a0, &[0xf0, 0xff, 0x81, 0xd0, 0, 0, 0, 0xc3]);
    /// `(slot*)`: one fewer; the last one empties it.
    pub const DONE_WITH: (usize, &[u8]) = (0x57b_c9b0, &[0xf0, 0xff, 0x89, 0xd0, 0, 0, 0]);
    /// `(resource*, u16 kind, u32 reference)`: makes a script resource.
    pub const RESOURCE: (usize, &[u8]) = (0xd3_baa0, &[0x66, 0x89, 0x51, 0x08, 0x48, 0x89, 0xc8]);
    /// `u32 (resource*)`: has the running script own it; its number.
    pub const REGISTER: (usize, &[u8]) = (0x1d8_88d0, &[0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce]);
    /// `void* ()`: what keeps the running script's resources.
    pub const KEEPER: (usize, &[u8]) = (0xa5_4d90, &[0x56, 0x48, 0x83, 0xec, 0x30]);
    /// The table of a sequence resource, and its kind.
    pub const TABLE: usize = 0x630_9800;
    pub const KIND: u16 = 3;
    /// The slots.
    pub const SLOTS: usize = 0x9e1_db60;
    pub const SLOT_SIZE: usize = 0xd8;
    pub const SLOT_COUNT: u32 = 128;
}

/// Where the game's code is, when all of [`inner`] is there.
fn base() -> Option<usize> {
    static BASE: AtomicU64 = AtomicU64::new(0);
    let known = BASE.load(Ordering::Relaxed) as usize;
    if known != 0 {
        return Some(known);
    }
    let base = host::title_base()?;
    let all = [inner::SLOT_OF, inner::USE, inner::DONE_WITH, inner::RESOURCE, inner::REGISTER, inner::KEEPER];
    if !all.iter().all(|(at, bytes)| host::starts_with(base + at, bytes)) {
        return None;
    }
    BASE.store(base as u64, Ordering::Relaxed);
    Some(base)
}

/// Runs `f` with the lock every native takes held.
fn locked<T>(f: impl FnOnce() -> T) -> Option<T> {
    if !host::runs_scripts() {
        return None;
    }
    let lock = host::game_lock()?;
    lock.take();
    let out = f();
    lock.release();
    Some(out)
}

/// A sequence of the game kept from being emptied.
#[derive(Debug)]
pub struct Held {
    slot: u32,
}

impl Held {
    /// The sequence `id`, as the script that made it knows it. Only on that
    /// script's thread, while it runs.
    fn new(id: i32) -> Option<Held> {
        let base = base()?;
        // SAFETY: the game's own functions, their code checked, called as
        // its natives call them and with their lock held.
        locked(|| unsafe {
            let slot_of: extern "C" fn(u32) -> u32 = std::mem::transmute(base + inner::SLOT_OF.0);
            let one_more: extern "C" fn(usize) = std::mem::transmute(base + inner::USE.0);
            let slot = slot_of(id as u32);
            (slot < inner::SLOT_COUNT).then(|| {
                one_more(base + inner::SLOTS + slot as usize * inner::SLOT_SIZE);
                Held { slot }
            })
        })?
    }

    /// Hands it to the script running now, under a number natives take;
    /// `CLEAR_SEQUENCE_TASK` with that number gives it up.
    fn number(self) -> Option<i32> {
        #[repr(C, align(32))]
        struct Resource([u64; 8]);
        let base = base()?;
        // SAFETY: as in `new`; the resource is bigger than the game's (38h
        // bytes), which copies it.
        let id = locked(|| unsafe {
            let keeper: extern "C" fn() -> usize = std::mem::transmute(base + inner::KEEPER.0);
            let make: extern "C" fn(*mut Resource, u16, u32) = std::mem::transmute(base + inner::RESOURCE.0);
            let register: extern "C" fn(*const Resource) -> u32 = std::mem::transmute(base + inner::REGISTER.0);
            if keeper() == 0 {
                return 0;
            }
            let mut r = Resource([0; 8]);
            make(&mut r, inner::KIND, self.slot);
            r.0[0] = (base + inner::TABLE) as u64;
            register(&r)
        })?;
        if id == 0 {
            return None;
        }
        // The resource is the user now.
        std::mem::forget(self);
        Some(id as i32)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let Some(base) = base() else { return };
        // Off the game's threads it is left used: a slot less until the
        // game ends.
        // SAFETY: as in `new`; it was counted there.
        locked(|| unsafe {
            let done_with: extern "C" fn(usize) = std::mem::transmute(base + inner::DONE_WITH.0);
            done_with(base + inner::SLOTS + self.slot as usize * inner::SLOT_SIZE);
        });
    }
}

/// A sequence a script made, as far as it matters here.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Plan {
    id: i32,
    steps: u32,
    /// The walk it begins with; looking at something meanwhile aside.
    walk: Option<RawWalk>,
    /// A step that is more than a look has been given.
    begun: bool,
}

impl Plan {
    fn step(&mut self, task: u64, walk: Option<RawWalk>) {
        self.steps += 1;
        if !self.begun && !only_a_look(task) {
            self.begun = true;
            self.walk = walk;
        }
    }
}

thread_local! {
    /// The sequence a script on this thread is making. It is made in one
    /// go, without the script giving way to another.
    static MAKING: Cell<Option<Plan>> = const { Cell::new(None) };
}
static PLANS: Mutex<Vec<Plan>> = Mutex::new(Vec::new());
const PLANS_KEPT: usize = 256;

/// Tasks a ped does along with whatever else it does. (The one that has it
/// look at something has no name, and is not watched.)
fn only_a_look(task: u64) -> bool {
    task == n::TASK_CLEAR_LOOK_AT
}

// ---- The watcher ------------------------------------------------------------

/// An order a script gave the steered ped.
#[derive(Debug)]
pub struct Given {
    pub task: u64,
    pub walk: Option<RawWalk>,
    /// The sequence that walk is the start of, and its steps.
    pub sequence: Option<(Held, u32)>,
    /// It is to go to somebody, or stay with them.
    pub company: Option<Company>,
}

/// What an order about somebody else asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// To go to them, this near.
    GoTo(f32),
    /// To stay with them.
    Stay,
    /// To fight them, or whoever is hostile.
    Fight,
}

/// An order to go to, stay with or fight another entity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Company {
    pub with: Guid,
    pub kind: Kind,
    task: u64,
    cells: [u64; Self::CELLS],
    count: usize,
}

impl Company {
    const CELLS: usize = 16;

    fn read(task: u64, cells: impl Iterator<Item = u64>) -> Option<Self> {
        let mut kept = [0; Self::CELLS];
        let mut count = 0;
        for c in cells {
            *kept.get_mut(count)? = c;
            count += 1;
        }
        let with = Guid { low: kept[2], high: kept[3] };
        // (ped, them, time, how near, speed)
        let near = f32::from_bits(kept[5] as u32);
        let kind = match task {
            n::TASK_GO_TO_ENTITY => Kind::GoTo(if near.is_finite() { near.clamp(0.0, 50.0) } else { 0.0 }),
            n::TASK_FOLLOW_TO_OFFSET_OF_ENTITY => Kind::Stay,
            _ => Kind::Fight,
        };
        ((with.low != 0 || kind == Kind::Fight) && count > 4).then_some(Company { with, kind, task, cells: kept, count })
    }

    #[cfg(test)]
    pub fn fight() -> Self {
        Company { with: Guid { low: 0, high: 0 }, kind: Kind::Fight, task: n::TASK_COMBAT_HATED_TARGETS, cells: [0; Self::CELLS], count: 0 }
    }

    /// The number scripts ask after it with, where it is known.
    pub fn status(&self) -> i32 {
        if matches!(self.kind, Kind::GoTo(_)) { STATUS_GO_TO_ENTITY } else { STATUS_OTHER }
    }

    /// Has the ped do it after all, as the script told it.
    pub fn give(&self, m: &Mod) -> bool {
        let args = self.cells[..self.count].iter().fold(Args::new(), |a, c| a.u64(*c));
        m.call(self.task, &args).is_some()
    }
}

/// The ped being steered (0, 0: none).
static STEERED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static GIVEN: Mutex<Option<Given>> = Mutex::new(None);
/// What the player is doing in the steered ped's stead, by the number
/// scripts ask for it with (0: nothing), and how often one asked.
static STANDS_FOR: AtomicI32 = AtomicI32::new(0);
static ASKED: AtomicU32 = AtomicU32::new(0);
/// The last walk a script gave any ped, for the log.
static SAMPLE: Mutex<Option<(Guid, RawWalk)>> = Mutex::new(None);

/// The steered ped is this player's own: only the mission's script counts.
static MINE: AtomicBool = AtomicBool::new(false);

/// As [`steer`], for this player's own ped (see `ownpart.rs`).
pub fn steer_mine(ped: Guid) {
    steer(Some(ped));
    MINE.store(true, Ordering::Relaxed);
}

pub fn steer(ped: Option<Guid>) {
    MINE.store(false, Ordering::Relaxed);
    let (low, high) = ped.map_or((0, 0), |p| (p.low, p.high));
    STEERED[1].store(high, Ordering::Relaxed);
    STEERED[0].store(low, Ordering::Relaxed);
}

/// The order a script last gave the steered ped, once.
pub fn given() -> Option<Given> {
    lock(&GIVEN).take()
}

pub fn sample() -> Option<(Guid, RawWalk)> {
    lock(&SAMPLE).take()
}

/// Has scripts that ask told that the steered ped is still at it, while a
/// player does its walk; `None` ends that. How often they had asked.
pub fn stand_for(status: Option<i32>) -> u32 {
    STANDS_FOR.store(status.unwrap_or(0), Ordering::Relaxed);
    ASKED.swap(0, Ordering::Relaxed)
}

/// Starts watching. How many natives are, of how many.
pub fn watch() -> (usize, usize) {
    let tasks = n::ALL.iter().filter(|(group, name, _)| *group == "TASK" && (name.starts_with("TASK_") || name.starts_with("_TASK_"))).map(|(_, _, id)| *id);
    let all: Vec<u64> = tasks.chain(UNNAMED_TASKS).chain([n::OPEN_SEQUENCE_TASK, n::CLOSE_SEQUENCE_TASK]).collect();
    let asks = [n::GET_SCRIPT_TASK_STATUS, n::GET_SEQUENCE_PROGRESS, DOES_AS_TOLD];
    let watch = || all.iter().filter(|id| host::watch_native(**id, on_task)).count() + asks.iter().filter(|id| host::watch_native(**id, on_ask)).count();
    let watched = host::watch_together(watch).unwrap_or_else(|why| {
        dlog!(Warn, "orders", "the task natives can't be watched: {why}");
        0
    });
    (watched, all.len() + asks.len())
}

/// A script gave a task, or began or ended a sequence. The mod's own calls
/// don't come here.
pub extern "C" fn on_task(id: u64, args: *const u64, argc: i32, _ret: *const u64) {
    if args.is_null() || argc < 1 {
        return;
    }
    // SAFETY: the host layer hands over `argc` cells of the script's call.
    let cell = |i: i32| if i < argc { unsafe { args.add(i as usize).read_unaligned() } } else { 0 };
    if id == n::OPEN_SEQUENCE_TASK {
        let at = cell(0) as usize;
        // SAFETY: checked readable; the native has just put the number there.
        let made = (at != 0 && host::readable(at, 4)).then(|| unsafe { (at as *const i32).read_unaligned() });
        MAKING.set(made.map(|id| Plan { id, steps: 0, walk: None, begun: false }));
        return;
    }
    if id == n::CLOSE_SEQUENCE_TASK {
        if let Some(plan) = MAKING.take().filter(|p| p.id == cell(0) as i32) {
            let mut plans = lock(&PLANS);
            plans.retain(|p| p.id != plan.id);
            if plans.len() >= PLANS_KEPT {
                plans.remove(0);
            }
            plans.push(plan);
        }
        return;
    }
    if argc < 2 {
        return;
    }
    let ped = Guid { low: cell(0), high: cell(1) };
    let walk = (id == n::TASK_FOLLOW_NAV_MESH_TO_COORD).then(|| RawWalk::read(cell(2) as usize)).flatten();
    if ped.low == 0 {
        if let Some(mut plan) = MAKING.get() {
            plan.step(id, walk);
            MAKING.set(Some(plan));
        }
        return;
    }
    if let Some(walk) = walk {
        lock(&SAMPLE).get_or_insert((ped, walk));
    }
    if ped.low != STEERED[0].load(Ordering::Relaxed) || ped.high != STEERED[1].load(Ordering::Relaxed) || only_a_look(id) {
        return;
    }
    if MINE.load(Ordering::Relaxed) && !crate::ownpart::counts() {
        return;
    }
    let company = [n::TASK_GO_TO_ENTITY, n::TASK_FOLLOW_TO_OFFSET_OF_ENTITY, n::TASK_COMBAT_PED, n::TASK_COMBAT_HATED_TARGETS].contains(&id).then(|| Company::read(id, (0..argc).map(cell))).flatten();
    let mut given = Given { task: id, walk, sequence: None, company };
    if [n::TASK_PERFORM_SEQUENCE, n::_TASK_PERFORM_SEQUENCE_2].contains(&id) {
        let sequence = cell(2) as i32;
        let plan = lock(&PLANS).iter().find(|p| p.id == sequence).copied();
        if let Some(plan) = plan
            && plan.walk.is_some()
            && let Some(held) = Held::new(sequence)
        {
            given.walk = plan.walk;
            given.sequence = Some((held, plan.steps));
        }
    }
    let before = lock(&GIVEN).replace(given);
    drop(before);
}

/// A script asked how a ped is getting on with its orders.
extern "C" fn on_ask(id: u64, args: *const u64, argc: i32, ret: *const u64) {
    let stands_for = STANDS_FOR.load(Ordering::Relaxed);
    if stands_for == 0 || args.is_null() || ret.is_null() || argc < 2 {
        return;
    }
    // SAFETY: as in `on_task`.
    let cell = |i: i32| if i < argc { unsafe { args.add(i as usize).read_unaligned() } } else { 0 };
    if cell(0) != STEERED[0].load(Ordering::Relaxed) || cell(1) != STEERED[1].load(Ordering::Relaxed) {
        return;
    }
    let answer = match id {
        // 1: at it.
        n::GET_SCRIPT_TASK_STATUS if cell(2) as i32 == stands_for => 1,
        // The walk is the first step.
        n::GET_SEQUENCE_PROGRESS if stands_for == STATUS_SEQUENCE => 0,
        DOES_AS_TOLD => 1,
        _ => return,
    };
    // SAFETY: the script's own cell for the answer, which the native has
    // just written.
    unsafe { ret.cast_mut().write_unaligned(answer) };
    ASKED.fetch_add(1, Ordering::Relaxed);
}

// ---- Orders -----------------------------------------------------------------

/// An order that is, or begins with, a walk.
#[derive(Debug)]
pub struct Order {
    pub walk: Walk,
    sequence: Option<(Held, u32)>,
}

impl Order {
    /// For a ped at `ped`: nothing when it is no walk.
    pub fn new(given: Given, ped: [f32; 3]) -> Option<Order> {
        let walk = given.walk?.walk(ped)?;
        Some(Order { walk, sequence: given.sequence })
    }

    /// The number scripts ask after it with.
    pub fn status(&self) -> i32 {
        if self.sequence.is_some() { STATUS_SEQUENCE } else { STATUS_WALK }
    }

    pub fn describe(&self) -> String {
        match &self.sequence {
            Some((_, steps)) => format!("a walk, the first of {steps} steps"),
            None => "a walk".into(),
        }
    }

    /// Has `ped` do it after all. What was given.
    pub fn give(self, m: &Mod, ped: Guid) -> &'static str {
        if let Some(id) = self.sequence.and_then(|(held, _)| held.number()) {
            let mut cell = id as i64;
            let given = m.call(n::TASK_PERFORM_SEQUENCE, &Args::new().guid(ped).int(id)).is_some();
            m.call(n::CLEAR_SEQUENCE_TASK, &Args::new().ptr(&mut cell));
            if given {
                return "the whole sequence";
            }
        }
        let mut s = NavSettings::of(&self.walk);
        if m.call(n::TASK_FOLLOW_NAV_MESH_TO_COORD, &Args::new().guid(ped).ptr(s.pointer())).is_some() { "the walk" } else { "nothing (the call failed)" }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(start: usize, to: [f32; 3]) -> RawWalk {
        let mut r = [0u32; 12];
        let s = start / 4;
        for (i, c) in to.iter().enumerate() {
            r[s + i] = c.to_bits();
        }
        r[s + 4] = 1.2f32.to_bits();
        r[s + 6] = 40000;
        r[s + 7] = 0.5f32.to_bits();
        r[s + 9] = 1.5f32.to_bits();
        RawWalk(r)
    }

    const AT: [f32; 3] = [-6850.0, 160.0, 12.0];

    #[test]
    fn a_walk_near_the_ped_is_read_from_either_place() {
        for start in RawWalk::STARTS {
            let w = raw(start, [-6840.0, 170.0, 12.5]).walk(AT).unwrap();
            assert_eq!(w, Walk { to: [-6840.0, 170.0, 12.5], speed: 1.2, near: 0.5, heading: 1.5 });
        }
    }

    #[test]
    fn nonsense_is_no_walk() {
        assert_eq!(RawWalk([0; 12]).walk(AT), None);
        assert_eq!(raw(0, [f32::NAN, 1.0, 1.0]).walk(AT), None);
        // The far side of the map.
        assert_eq!(raw(0, [2000.0, 3000.0, 12.0]).walk(AT), None);
    }

    #[test]
    fn a_player_is_there_sooner_than_the_ped_has_to_be() {
        let w = raw(0, [-6840.0, 170.0, 12.5]).walk(AT).unwrap();
        assert!(!w.done(AT));
        assert!(w.done([-6840.5, 170.5, 12.4]));
        // Under it on another floor is not there.
        assert!(!w.done([-6840.0, 170.0, 20.0]));
    }

    #[test]
    fn a_sequence_counts_as_a_walk_only_when_it_begins_with_one() {
        let walk = Some(raw(0, AT));
        let new = || Plan { id: 1, steps: 0, walk: None, begun: false };
        let mut p = new();
        p.step(n::TASK_CLEAR_LOOK_AT, None);
        p.step(n::TASK_FOLLOW_NAV_MESH_TO_COORD, walk);
        p.step(n::TASK_STAND_STILL, None);
        assert_eq!((p.walk, p.steps), (walk, 3));
        let mut p = new();
        p.step(n::TASK_STAND_STILL, None);
        p.step(n::TASK_FOLLOW_NAV_MESH_TO_COORD, walk);
        assert_eq!(p.walk, None);
    }

    #[test]
    fn an_order_to_go_to_somebody_is_read_as_one() {
        let cells = [1, 2, 3, 4, 20000, 0.85f32.to_bits() as u64, 1.25f32.to_bits() as u64];
        let c = Company::read(n::TASK_GO_TO_ENTITY, cells.into_iter()).unwrap();
        assert_eq!((c.with, c.kind), (Guid { low: 3, high: 4 }, Kind::GoTo(0.85)));
        assert_eq!(Company::read(n::TASK_FOLLOW_TO_OFFSET_OF_ENTITY, cells.into_iter()).unwrap().kind, Kind::Stay);
        assert_eq!(Company::read(n::TASK_COMBAT_HATED_TARGETS, cells.into_iter()).unwrap().kind, Kind::Fight);
        // Nobody to go to; more than is kept.
        assert_eq!(Company::read(n::TASK_GO_TO_ENTITY, [1, 2, 0, 0, 0, 0].into_iter()), None);
        assert_eq!(Company::read(n::TASK_GO_TO_ENTITY, [1; 17].into_iter()), None);
    }

    /// One test, for what the watchers keep is shared.
    #[test]
    fn orders_for_the_steered_ped_are_noticed_and_no_others() {
        let none = std::ptr::null();
        steer(Some(Guid { low: 0x11, high: 0x22 }));
        given();
        on_task(n::TASK_STAND_STILL, [0x11u64, 0x33, 0].as_ptr(), 3, none);
        on_task(n::TASK_CLEAR_LOOK_AT, [0x11u64, 0x22, 0].as_ptr(), 3, none);
        assert!(given().is_none());
        on_task(n::TASK_STAND_STILL, [0x11u64, 0x22, 0].as_ptr(), 3, none);
        assert_eq!(given().map(|g| (g.task, g.walk)), Some((n::TASK_STAND_STILL, None)));
        assert!(given().is_none(), "told once");

        // A script that asks is told the walk is being done, but only then,
        // of that ped, and of that task.
        let ask = |ped: [u64; 2], what: i32| {
            let ret = Cell::new(7u64);
            on_ask(n::GET_SCRIPT_TASK_STATUS, [ped[0], ped[1], what as u64].as_ptr(), 3, ret.as_ptr());
            ret.get()
        };
        assert_eq!(ask([0x11, 0x22], STATUS_WALK), 7);
        stand_for(Some(STATUS_WALK));
        assert_eq!(ask([0x11, 0x22], STATUS_WALK), 1);
        assert_eq!(ask([0x11, 0x22], STATUS_ANIM_SCENE), 7);
        assert_eq!(ask([0x12, 0x22], STATUS_WALK), 7);
        assert_eq!(stand_for(None), 1);

        steer(None);
        on_task(n::TASK_STAND_STILL, [0x11u64, 0x22, 0].as_ptr(), 3, none);
        assert!(given().is_none());
    }
}
