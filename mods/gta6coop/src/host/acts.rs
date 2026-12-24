//! The things a script lets the player do at a spot ("Open", "Climb").
//!
//! A script makes a spot from a name and a place, gets each action there by
//! name, and leaves a callback on the action. The game calls those callbacks
//! once the player has done it. Here the actions made are kept, the ones
//! done are noted, and one can be reported done without the player.
//!
//! The two places in the game's code are for game 1.0.2.1 and are compared
//! with what is expected there before they are used.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::run::{self, title_base, watch as watch_native};
use super::win::readable;
use super::{detour, guard, lock};

/// Not in the catalogue. Make a spot: (name hash, place, ...) -> spot.
pub const MAKE_SPOT: u64 = 0x4c94_1fa2_c856_14fe;
/// The same, with fewer arguments after the place.
pub const MAKE_SPOT_2: u64 = 0x8035_4d9f_d1e3_c19f;
/// An action of a spot: (spot, name hash) -> action.
pub const ACTION_OF: u64 = 0xa484_b343_073a_bc02;

/// Tells an action's callbacks that it is done: (the action's object).
const TELL: (usize, [u8; 16]) = (0x36c_2f30, [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0xa8]);
/// An action's object by its handle, or null: (handle) -> object.
const OBJECT: (usize, [u8; 6]) = (0x9e_4c30, [0x56, 0x48, 0x83, 0xec, 0x20, 0xe8]);
/// How many callbacks the object has, and the most it can.
const CALLBACKS_AT: usize = 0x864;
const CALLBACKS_MAX: u32 = 16;

/// The most spots and actions kept; the oldest go first.
const KEPT: usize = 512;

/// An action, the same in both players' games.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Act {
    /// The script that made it.
    pub script: u32,
    pub spot: u32,
    pub action: u32,
    pub pos: [f32; 3],
}

#[derive(Default)]
struct Kept {
    /// Handle, script, name, place.
    spots: VecDeque<(i32, u32, u32, [f32; 3])>,
    acts: VecDeque<(i32, Act)>,
    done: Vec<Act>,
    /// Made since last asked, for the log.
    made: Vec<Act>,
}

static KEEP: Mutex<Kept> = Mutex::new(Kept { spots: VecDeque::new(), acts: VecDeque::new(), done: Vec::new(), made: Vec::new() });
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static OBJECT_OF: AtomicUsize = AtomicUsize::new(0);
/// The mod itself is telling the callbacks.
static OURS: AtomicBool = AtomicBool::new(false);

fn push<T>(to: &mut VecDeque<T>, one: T) {
    if to.len() >= KEPT {
        to.pop_front();
    }
    to.push_back(one);
}

/// A vector's two cells: x and y in the first, z in the second.
fn place(a: u64, b: u64) -> [f32; 3] {
    [f32::from_bits(a as u32), f32::from_bits((a >> 32) as u32), f32::from_bits(b as u32)]
}

extern "C" fn on_spot(_: u64, args: *const u64, argc: i32, ret: *const u64) {
    if argc < 3 || args.is_null() || ret.is_null() {
        return;
    }
    // SAFETY: the script's own cells, as many as it says.
    let (name, pos, handle) = unsafe { (*args as u32, place(*args.add(1), *args.add(2)), *ret as i32) };
    let Some(script) = run::calling_script().filter(|_| handle > 0) else { return };
    let mut k = lock(&KEEP);
    k.spots.retain(|s| s.0 != handle);
    push(&mut k.spots, (handle, script, name, pos));
}

extern "C" fn on_action(_: u64, args: *const u64, argc: i32, ret: *const u64) {
    if argc < 2 || args.is_null() || ret.is_null() {
        return;
    }
    // SAFETY: as above.
    let (spot, action, handle) = unsafe { (*args as i32, *args.add(1) as u32, *ret as i32) };
    let mut k = lock(&KEEP);
    let Some(&(_, script, name, pos)) = k.spots.iter().find(|s| s.0 == spot && handle > 0) else { return };
    let act = Act { script, spot: name, action, pos };
    if k.acts.iter().any(|a| *a == (handle, act)) {
        return;
    }
    k.acts.retain(|a| a.0 != handle);
    push(&mut k.acts, (handle, act));
    if k.made.len() < KEPT {
        k.made.push(act);
    }
}

fn object(handle: i32) -> usize {
    let f = OBJECT_OF.load(Ordering::Acquire);
    if f == 0 {
        return 0;
    }
    // SAFETY: the game's own function, checked by `watch`; it takes a handle
    // and only looks it up.
    unsafe { std::mem::transmute::<usize, extern "C" fn(i32) -> usize>(f)(handle) }
}

/// In place of the game's [`TELL`], on whichever thread the game calls it.
extern "C" fn on_tell(at: usize) {
    if !run::stopped() && !OURS.load(Ordering::Relaxed) {
        let acts: Vec<(i32, Act)> = lock(&KEEP).acts.iter().copied().collect();
        if let Some(&(_, act)) = acts.iter().rev().find(|a| object(a.0) == at) {
            lock(&KEEP).done.push(act);
        }
    }
    // SAFETY: the original, set before the hook went live.
    unsafe { std::mem::transmute::<usize, extern "C" fn(usize)>(ORIGINAL.load(Ordering::Acquire))(at) }
}

/// Starts keeping the actions scripts make and noting the ones done. Once.
pub fn watch() -> Result<(), String> {
    let base = title_base().ok_or("the game's code isn't where it should be")?;
    let same = |at: usize, code: &[u8]| {
        // SAFETY: read only when it can be.
        readable(at, code.len()) && unsafe { std::slice::from_raw_parts(at as *const u8, code.len()) } == code
    };
    if !same(base + TELL.0, &TELL.1) || !same(base + OBJECT.0, &OBJECT.1) {
        return Err("this build of the game is another one".into());
    }
    if ![(MAKE_SPOT, on_spot as super::run::NativeWatcher), (MAKE_SPOT_2, on_spot), (ACTION_OF, on_action)].iter().all(|&(id, w)| watch_native(id, w)) {
        return Err("the natives can't be watched".into());
    }
    OBJECT_OF.store(base + OBJECT.0, Ordering::Release);
    // SAFETY: a function of one argument, compared above, and ours that
    // takes the same.
    unsafe { detour::hook(base + TELL.0, on_tell as *const () as usize, None, |o| ORIGINAL.store(o, Ordering::Release)) }
}

/// The actions the player has done since last asked.
pub fn done() -> Vec<Act> {
    std::mem::take(&mut lock(&KEEP).done)
}

/// The actions scripts made since last asked.
pub fn made() -> Vec<Act> {
    std::mem::take(&mut lock(&KEEP).made)
}

/// How many actions are kept, for the log.
pub fn kept() -> usize {
    lock(&KEEP).acts.len()
}

/// The handles of the actions like `act` within `near` metres of its place,
/// the nearest first, the newest first of those as near.
pub fn like(act: &Act, near: f32) -> Vec<i32> {
    pick(lock(&KEEP).acts.iter().rev().copied(), act, near)
}

fn pick(acts: impl Iterator<Item = (i32, Act)>, act: &Act, near: f32) -> Vec<i32> {
    let mut found: Vec<(f32, i32)> = acts
        .filter(|(_, a)| (a.script, a.spot, a.action) == (act.script, act.spot, act.action))
        .map(|(h, a)| (a.pos.iter().zip(act.pos).map(|(p, q)| (p - q).powi(2)).sum::<f32>().sqrt(), h))
        .filter(|(d, _)| *d <= near)
        .collect();
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    found.into_iter().map(|(_, h)| h).collect()
}

/// Tells the script's callbacks on action `handle` that it is done.
/// `Ok(false)`: not now, as it is gone or nothing waits for it. Only from
/// the tick.
pub fn tell(handle: i32) -> Result<bool, String> {
    extern "C" fn look(out: *mut usize, handle: usize) {
        // SAFETY: the caller's own variable.
        unsafe { *out = object(handle as i32) };
    }
    let original = ORIGINAL.load(Ordering::Acquire);
    if original == 0 || !run::on_tick() {
        return Err("not watching".into());
    }
    let mut at = 0usize;
    // SAFETY: `look` with its own arguments.
    unsafe { guard::call(look as *const () as usize, &raw mut at as usize, handle as usize) }.map_err(|f| run::describe(&f))?;
    if at == 0 || !readable(at + CALLBACKS_AT, 4) {
        return Ok(false);
    }
    // SAFETY: readable, as just checked.
    let waiting = unsafe { std::ptr::read_unaligned((at + CALLBACKS_AT) as *const u32) };
    if !(1..=CALLBACKS_MAX).contains(&waiting) {
        return Ok(false);
    }
    OURS.store(true, Ordering::Relaxed);
    // SAFETY: the game's own function with an object of its kind.
    let r = run::as_scripts(|| unsafe { guard::call(original, at, 0) });
    OURS.store(false, Ordering::Relaxed);
    r.map(|()| true).map_err(|f| {
        run::let_go();
        run::describe(&f)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vector_is_read_from_its_two_cells() {
        let v = [-6859.32f32, 170.88, 18.98];
        let cells = (u64::from(v[1].to_bits()) << 32 | u64::from(v[0].to_bits()), u64::from(v[2].to_bits()));
        assert_eq!(place(cells.0, cells.1), v);
    }

    #[test]
    fn the_same_action_is_found_in_the_other_game() {
        let window = Act { script: 1, spot: 2, action: 3, pos: [10.0, 0.0, 0.0] };
        let acts = [
            (7, Act { pos: [12.0, 0.0, 0.0], ..window }),
            (8, Act { pos: [10.1, 0.0, 0.0], ..window }),
            (9, Act { action: 4, ..window }),
            (10, Act { script: 5, ..window }),
            (11, Act { pos: [40.0, 0.0, 0.0], ..window }),
        ];
        assert_eq!(pick(acts.into_iter(), &window, 3.0), vec![8, 7]);
        assert!(pick(acts.into_iter(), &Act { spot: 9, ..window }, 3.0).is_empty());
    }
}
