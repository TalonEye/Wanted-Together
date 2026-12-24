//! Bringing the host up, the tick, and calling and watching natives.
//!
//! The mod's tick runs once a frame inside a game script's call to
//! `PLAYER_PED_ID` (many scripts make it, every frame), always in the same
//! script: natives work only on a thread that runs the game's scripts. It
//! runs on a stack of its own (a fiber), as a script's is small.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::{Duration, Instant};

use larp_mod_api::Guid;

use super::guard::{self, Fault};
use super::image::{self, Image};
use super::{detour, input, lock, overlay, phone, say, thread, win};

const PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
const GET_FRAME_COUNT: u64 = 0x030E_FF3E_8820_56A7;
const GET_ID_OF_THIS_THREAD: u64 = 0x9410_969F_AAAD_A3CB;
/// The natives the tick itself needs.
pub const NEEDED: [u64; 3] = [PLAYER_PED_ID, GET_FRAME_COUNT, GET_ID_OF_THIS_THREAD];

/// What a native's handler is given.
#[repr(C)]
struct NativeContext {
    args: *mut u64,
    ret: *mut u64,
    argc: i32,
    retc: i32,
}

type Handler = extern "C" fn(*mut NativeContext);

pub const MAX_ARGS: usize = 32;

/// Told of a script's call to a native right after it: the native's id, the
/// script's argument cells and how many, and the result cells (null for
/// none). Runs on the game thread that made the call: it must return at
/// once, call no natives and write nothing through its pointers.
pub type NativeWatcher = extern "C" fn(id: u64, args: *const u64, argc: i32, ret: *const u64);

static IMAGE: OnceLock<Image> = OnceLock::new();
static HANDLERS: OnceLock<HashMap<u64, usize>> = OnceLock::new();
static STOPPED: AtomicBool = AtomicBool::new(false);

pub fn image() -> Option<&'static Image> {
    IMAGE.get()
}

pub fn natives_found() -> usize {
    HANDLERS.get().map_or(0, HashMap::len)
}

fn handler(id: u64) -> Option<usize> {
    HANDLERS.get()?.get(&id).copied()
}

pub fn exists(id: u64) -> bool {
    handler(id).is_some()
}

pub fn stopped() -> bool {
    STOPPED.load(Ordering::Relaxed)
}

/// Stops the mod for the rest of this game run.
fn stop(why: &str) {
    if !STOPPED.swap(true, Ordering::Relaxed) {
        say(&format!("stopped: {why}"));
        overlay::notice(&format!("Wanted Together stopped: {why}"), 20_000);
    }
}

// ---- Who runs the mod -------------------------------------------------------

const NOBODY: u8 = 0;
const HOST: u8 = 1;
const RUNNER: u8 = 2;
/// Who gives the mod its table: this host, or a runner that has one.
static RUNS_IT: AtomicU8 = AtomicU8::new(NOBODY);

fn claim(who: u8) -> bool {
    RUNS_IT.compare_exchange(NOBODY, who, Ordering::AcqRel, Ordering::Acquire).is_ok()
}

/// Whether the mod may start with the table it was just handed: the host's
/// own, or a runner's when the host hasn't begun (it then never does).
pub fn may_start() -> bool {
    if RUNS_IT.load(Ordering::Acquire) == HOST { on_tick() } else { claim(RUNNER) }
}

// ---- Bring-up ---------------------------------------------------------------

/// Waits for the game on a thread of its own, then hooks it.
pub fn start() {
    // Without a thread there is no co-op, and nothing to tell it with.
    let _ = std::thread::Builder::new().name("wanted-together".into()).spawn(bring_up);
}

fn bring_up() {
    const GAME_WITHIN: Duration = Duration::from_secs(600);
    const NATIVES_WITHIN: Duration = Duration::from_secs(60);
    if !first_copy() || runner_has_table() {
        return;
    }
    let started = Instant::now();
    let image = loop {
        if let Some(i) = image::find() {
            break i;
        }
        if started.elapsed() > GAME_WITHIN {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    super::open_log();
    say(&format!("Wanted Together {}: the game (build {}) is at {:#x}", env!("CARGO_PKG_VERSION"), image.build, image.base));
    overlay::start();
    let mapped = Instant::now();
    let handlers = loop {
        let found = image::natives(&image);
        if NEEDED.iter().all(|id| found.contains_key(id)) {
            break found;
        }
        if mapped.elapsed() > NATIVES_WITHIN {
            return stop(&format!("this game version isn't supported ({} natives found)", found.len()));
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    if let Some(why) = keep_out() {
        return stop(&why);
    }
    if !claim(HOST) {
        return say("the runner started the mod itself: nothing to do");
    }
    say(&format!("{} natives found in {:.1} s", handlers.len(), mapped.elapsed().as_secs_f32()));
    let (ped, frames, script) = (handlers[&PLAYER_PED_ID], handlers[&GET_FRAME_COUNT], handlers[&GET_ID_OF_THIS_THREAD]);
    FRAMES.store(frames, Ordering::Relaxed);
    SCRIPT.store(script, Ordering::Relaxed);
    let _ = HANDLERS.set(handlers);
    let _ = IMAGE.set(image);
    super::go_active();
    input::start();
    phone::start();
    // SAFETY: the native's handler, and a function of the same kind; the
    // DLL was pinned at load.
    if let Err(why) = unsafe { detour::hook(ped, on_player_ped as *const () as usize, None, |o| PED.store(o, Ordering::Release)) } {
        stop(&format!("the game couldn't be hooked: {why}"));
    }
}

/// Whether no other copy of this build runs in the process.
fn first_copy() -> bool {
    const ALREADY_EXISTS: u32 = 183;
    let name = win::wide(&format!("Local\\WantedTogether-{}", std::process::id()));
    // SAFETY: a NUL-ended name; the handle is kept for the process's life.
    unsafe {
        let h = win::CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        !h.is_null() && win::GetLastError() != ALREADY_EXISTS
    }
}

/// Whether the program that runs the game starts mods itself, with a table
/// (`larp_mod_main` is then named in it).
fn runner_has_table() -> bool {
    let name = b"larp_mod_main";
    let file = win::module_path(std::ptr::null_mut()).and_then(|p| std::fs::read(p).ok());
    file.is_some_and(|f| f.windows(name.len()).any(|w| w == name))
}

/// Why the mod must not run in this process, if so.
fn keep_out() -> Option<String> {
    if let Some(name) = image::anti_cheat() {
        return Some(format!("an anti-cheat ({name}) is loaded; it is for offline story mode only"));
    }
    old_copy().map(|file| format!("an older copy is installed too ({file}): remove it and restart the game"))
}

/// The file of an older Wanted Together (one that ran under ViceHook).
fn old_copy() -> Option<String> {
    win::modules().into_iter().find_map(|m| {
        let file = win::module_path(m)?.file_name()?.to_string_lossy().into_owned();
        let ours = file.to_lowercase().starts_with("gta6coop") && win::export(m, c"larp_mod_main").is_some();
        (ours && win::export(m, c"wanted_together_host").is_none()).then_some(file)
    })
}

/// Marks a build that brings its own host (see [`old_copy`]).
#[unsafe(no_mangle)]
pub extern "C" fn wanted_together_host() -> u32 {
    1
}

/// Looks now and then for a reason to stop that came later.
pub fn check_again() {
    if let Some(why) = keep_out() {
        stop(&why);
    }
}

// ---- The tick ---------------------------------------------------------------

/// `PLAYER_PED_ID`'s original, and the handlers of the two others needed.
static PED: AtomicUsize = AtomicUsize::new(0);
static FRAMES: AtomicUsize = AtomicUsize::new(0);
static SCRIPT: AtomicUsize = AtomicUsize::new(0);
/// The thread the tick is running on; 0 between ticks.
static TICKING: AtomicU32 = AtomicU32::new(0);
static TICKED: AtomicI32 = AtomicI32::new(i32::MIN);

/// Whether this is the thread the mod's tick runs on, during it.
pub fn on_tick() -> bool {
    TICKING.load(Ordering::Relaxed) == win::thread_id()
}

/// Runs `call`, which has the game run a script's code, as if between ticks:
/// what that code asks is watched, and answered as [`player_as`] has it. No
/// tick starts meanwhile, as this one isn't over.
pub fn as_scripts<R>(call: impl FnOnce() -> R) -> R {
    let ticking = TICKING.swap(0, Ordering::Relaxed);
    let r = call();
    TICKING.store(ticking, Ordering::Relaxed);
    r
}

fn run_handler(at: usize, ctx: *mut NativeContext) {
    // SAFETY: `at` is a native's handler (or the way to its original).
    let f = unsafe { std::mem::transmute::<usize, Handler>(at) };
    f(ctx);
}

/// Room for a native's arguments or results.
#[repr(align(16))]
struct Cells<const N: usize>([u64; N]);

/// An int from a native that takes nothing.
fn ask(at: usize) -> i32 {
    let (mut args, mut ret) = (Cells([0; 4]), Cells([0; 4]));
    run_handler(at, &mut NativeContext { args: args.0.as_mut_ptr(), ret: ret.0.as_mut_ptr(), argc: 0, retc: 4 });
    ret.0[0] as i32
}

extern "C" fn on_player_ped(ctx: *mut NativeContext) {
    static ELECT: Mutex<Elect> = Mutex::new(Elect::new());
    run_handler(PED.load(Ordering::Acquire), ctx);
    if stopped() || on_tick() {
        return;
    }
    answer_as(ctx);
    let frame = ask(FRAMES.load(Ordering::Relaxed));
    if frame == TICKED.load(Ordering::Relaxed) {
        return;
    }
    let script = ask(SCRIPT.load(Ordering::Relaxed));
    let go = match ELECT.try_lock() {
        Ok(mut e) => e.go(frame, script),
        Err(TryLockError::Poisoned(e)) => e.into_inner().go(frame, script),
        Err(TryLockError::WouldBlock) => false,
    };
    if go {
        TICKED.store(frame, Ordering::Relaxed);
        round();
    }
}

// ---- Another player for one script ------------------------------------------

const GET_HASH_OF_THIS_SCRIPT_NAME: u64 = 0xA3D9_B69F_43D3_6D80;
static NAME_OF: AtomicUsize = AtomicUsize::new(0);
/// The script to be told of another player (its name's hash, 0 for none),
/// and that player's ped.
static AS_SCRIPT: AtomicU32 = AtomicU32::new(0);
static AS_PED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The thread told so, from its first question on; 0 for none.
static AS_THREAD: AtomicI32 = AtomicI32::new(0);

/// Has the game script of this name hash told that the player is `ped`, from
/// its next first question until this is called with `None`.
pub fn player_as(who: Option<(u32, Guid)>) {
    let Some((script, ped)) = who else {
        AS_SCRIPT.store(0, Ordering::Release);
        AS_THREAD.store(0, Ordering::Release);
        return;
    };
    let Some(name_of) = handler(GET_HASH_OF_THIS_SCRIPT_NAME) else { return };
    NAME_OF.store(name_of, Ordering::Relaxed);
    AS_PED[0].store(ped.low, Ordering::Relaxed);
    AS_PED[1].store(ped.high, Ordering::Relaxed);
    if AS_SCRIPT.swap(script, Ordering::AcqRel) != script {
        AS_THREAD.store(0, Ordering::Release);
    }
}

/// Whether a script is told so now.
pub fn telling_script() -> bool {
    AS_THREAD.load(Ordering::Relaxed) != 0
}

/// In a watcher: the script calling is the one told so, and `ped` is who it
/// takes for the player.
pub fn is_player_as(ped: Guid) -> bool {
    let thread = AS_THREAD.load(Ordering::Acquire);
    thread != 0
        && ped.low == AS_PED[0].load(Ordering::Relaxed)
        && ped.high == AS_PED[1].load(Ordering::Relaxed)
        && ask(SCRIPT.load(Ordering::Relaxed)) == thread
}

/// In a watcher: the name's hash of the script calling.
pub fn calling_script() -> Option<u32> {
    Some(ask(handler(GET_HASH_OF_THIS_SCRIPT_NAME)?) as u32).filter(|&h| h != 0)
}

/// In a watcher: the script calling is the one told so.
pub fn told_script_calls() -> bool {
    let thread = AS_THREAD.load(Ordering::Acquire);
    thread != 0 && ask(SCRIPT.load(Ordering::Relaxed)) == thread
}

/// Puts the other player's ped in the answer when it is that script asking.
fn answer_as(ctx: *mut NativeContext) {
    let script = AS_SCRIPT.load(Ordering::Acquire);
    if script == 0 {
        return;
    }
    let me = ask(SCRIPT.load(Ordering::Relaxed));
    match AS_THREAD.load(Ordering::Acquire) {
        0 if ask(NAME_OF.load(Ordering::Relaxed)) as u32 == script => AS_THREAD.store(me, Ordering::Release),
        told if told == me && me != 0 => {}
        _ => return,
    }
    // SAFETY: the caller's own cells; the answer is a ped, of two.
    unsafe {
        let ret = (*ctx).ret;
        if !ret.is_null() {
            *ret = AS_PED[0].load(Ordering::Relaxed);
            *ret.add(1) = AS_PED[1].load(Ordering::Relaxed);
        }
    }
}

/// Which script the tick runs in: of those seen over a while, the one there
/// on the most frames; another once it is gone.
struct Elect {
    frame: i32,
    /// Frames watched, or missed by the chosen one.
    frames: u32,
    /// Script, the last frame it was seen on, on how many.
    seen: Vec<(i32, i32, u32)>,
    chosen: Option<i32>,
    ticked: bool,
}

impl Elect {
    const WATCH: u32 = 60;
    const MISSING: u32 = 90;

    const fn new() -> Self {
        Elect { frame: i32::MIN, frames: 0, seen: Vec::new(), chosen: None, ticked: false }
    }

    /// `script` made the call on `frame`: whether to tick now.
    fn go(&mut self, frame: i32, script: i32) -> bool {
        if frame != self.frame {
            self.frame = frame;
            self.frames += 1;
            self.ticked = false;
            if self.chosen.is_some() && self.frames > Self::MISSING {
                *self = Elect { frame, ..Elect::new() };
            } else if self.chosen.is_none() && self.frames > Self::WATCH {
                self.chosen = self.seen.iter().max_by_key(|s| s.2).map(|s| s.0);
                self.frames = 0;
            }
        }
        match self.chosen {
            Some(c) if c == script && !self.ticked => {
                self.frames = 0;
                self.ticked = true;
                true
            }
            Some(_) => false,
            None => {
                match self.seen.iter_mut().find(|s| s.0 == script) {
                    Some(s) if s.1 != frame => (s.1, s.2) = (frame, s.2 + 1),
                    Some(_) => {}
                    None => self.seen.push((script, frame, 1)),
                }
                false
            }
        }
    }
}

/// The mod's own stack, and the game's to go back to.
static OURS: AtomicUsize = AtomicUsize::new(0);
static BACK: AtomicUsize = AtomicUsize::new(0);

/// One round of the mod, on its own stack.
fn round() {
    static BUSY: AtomicBool = AtomicBool::new(false);
    const COMMIT: usize = 256 << 10;
    const RESERVE: usize = 4 << 20;
    const FLOAT_SWITCH: u32 = 1;
    if BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    // SAFETY: only one round at a time gets here. The thread becomes a fiber
    // for it if it isn't one, and the mod's fiber always switches back to it.
    unsafe {
        let mut ours = OURS.load(Ordering::Relaxed) as *mut c_void;
        if ours.is_null() {
            ours = win::CreateFiberEx(COMMIT, RESERVE, FLOAT_SWITCH, on_our_stack, std::ptr::null_mut());
            OURS.store(ours as usize, Ordering::Relaxed);
        }
        let was_fiber = win::IsThreadAFiber() != 0;
        let back = if was_fiber { current_fiber() } else { win::ConvertThreadToFiberEx(std::ptr::null_mut(), FLOAT_SWITCH) };
        if ours.is_null() || back.is_null() {
            stop("Windows gave it no stack");
        } else {
            BACK.store(back as usize, Ordering::Relaxed);
            TICKING.store(win::thread_id(), Ordering::Relaxed);
            win::SwitchToFiber(ours);
            TICKING.store(0, Ordering::Relaxed);
        }
        if !was_fiber && !back.is_null() {
            win::ConvertFiberToThread();
        }
    }
    BUSY.store(false, Ordering::Release);
}

/// The fiber this thread runs (`GetCurrentFiber`, which is only a macro).
unsafe fn current_fiber() -> *mut c_void {
    let fiber: *mut c_void;
    // SAFETY: the TEB's FiberData, always readable.
    unsafe { std::arch::asm!("mov {}, gs:[0x20]", out(reg) fiber, options(nostack, readonly, preserves_flags)) };
    fiber
}

extern "system" fn on_our_stack(_: *mut c_void) {
    extern "C" fn mod_round(_: usize, _: usize) {
        super::round();
    }
    loop {
        HELD_BEFORE.store(lock_held(), Ordering::Relaxed);
        // SAFETY: a function of our own that takes nothing it uses.
        if let Err(f) = unsafe { guard::call(mod_round as *const () as usize, 0, 0) } {
            let_go();
            stop(&format!("an error ({})", describe(&f)));
        }
        // SAFETY: the fiber that switched here.
        unsafe { win::SwitchToFiber(BACK.load(Ordering::Relaxed) as *mut c_void) };
    }
}

// ---- Calling natives --------------------------------------------------------

/// Natives that faulted, and how often in a row.
static FAULTS: Mutex<Vec<(u64, u32)>> = Mutex::new(Vec::new());
const FAULTS_ALLOWED: u32 = 3;

/// Calls native `id`; `None` when it can't be, or it faulted. Only from the
/// tick.
pub fn invoke(id: u64, given: &[u64]) -> Option<[u64; 4]> {
    if !on_tick() || given.len() > MAX_ARGS {
        return None;
    }
    let at = handler(id)?;
    let before = lock(&FAULTS).iter().find(|f| f.0 == id).map_or(0, |f| f.1);
    if before >= FAULTS_ALLOWED {
        return None;
    }
    let (mut args, mut ret) = (Cells([0; MAX_ARGS]), Cells([0; 16]));
    args.0[..given.len()].copy_from_slice(given);
    let mut ctx = NativeContext { args: args.0.as_mut_ptr(), ret: ret.0.as_mut_ptr(), argc: given.len() as i32, retc: 4 };
    // SAFETY: the native's handler with a context of its kind.
    match unsafe { guard::call(at, &raw mut ctx as usize, 0) } {
        Ok(()) => {
            if before > 0 {
                lock(&FAULTS).retain(|f| f.0 != id);
            }
            Some([ret.0[0], ret.0[1], ret.0[2], ret.0[3]])
        }
        Err(f) => {
            let freed = let_go();
            let mut faults = lock(&FAULTS);
            faults.retain(|f| f.0 != id);
            faults.push((id, before + 1));
            let end = if before + 1 >= FAULTS_ALLOWED { "; not called again" } else { "" };
            say(&format!("native {id:016x} faulted: {}{}{end}", describe(&f), if freed { ", the game's lock given back" } else { "" }));
            None
        }
    }
}

pub fn describe(f: &Fault) -> String {
    let at = match image() {
        Some(i) if (i.base..i.base + i.size).contains(&f.at) => format!("game+{:#x}", f.at - i.base),
        _ => format!("{:#x}", f.at),
    };
    let access = f.access.map_or(String::new(), |(kind, to)| {
        let kind = match kind {
            0 => "reading",
            1 => "writing",
            _ => "running",
        };
        format!(" {kind} {to:#x}")
    });
    format!("{:08x} at {at}{access}", f.code)
}

/// How often the tick's thread held the lock natives take when it began.
static HELD_BEFORE: AtomicU32 = AtomicU32::new(0);

fn lock_held() -> u32 {
    thread::game_lock().map_or(0, |l| l.held())
}

/// Gives back what a native that faulted kept of the lock they all take:
/// left held, it stops every script for good. Whether there was anything.
pub fn let_go() -> bool {
    thread::game_lock().is_some_and(|l| l.back_to(HELD_BEFORE.load(Ordering::Relaxed)))
}

// ---- Watching natives -------------------------------------------------------

const WATCHERS_EACH: usize = 4;
/// Natives that can be watched at once.
const WATCHED_MAX: usize = 512;

struct Watched {
    id: AtomicU64,
    original: AtomicUsize,
    watchers: [AtomicUsize; WATCHERS_EACH],
}

static WATCHED: [Watched; WATCHED_MAX] = [const { Watched { id: AtomicU64::new(0), original: AtomicUsize::new(0), watchers: [const { AtomicUsize::new(0) }; WATCHERS_EACH] } }; WATCHED_MAX];
/// How many of them are in use.
static WATCHING: Mutex<usize> = Mutex::new(0);

/// Has `watcher` told of each call a game script makes to native `id`; the
/// mod's own calls are left out. False when it can't be (`PLAYER_PED_ID`
/// carries the tick).
pub fn watch(id: u64, watcher: NativeWatcher) -> bool {
    let Some(at) = handler(id).filter(|_| id != PLAYER_PED_ID) else { return false };
    watch_at(id, at, watcher)
}

/// Where the game's code is loaded, worked out from two natives whose
/// place in it is known (`catalog`): none if they disagree, which they
/// would on another build of the game.
pub fn title_base() -> Option<usize> {
    let of = |id: u64| Some(handler(id)?.checked_sub(larp_mod_api::catalog::info(id)?.rva as usize)?);
    let (a, b) = (of(PLAYER_PED_ID)?, of(larp_mod_api::natives::GET_GAME_TIMER)?);
    (a == b && a & 0xffff == 0).then_some(a)
}

/// As [`watch`], for a handler that is not a native's but is called the
/// same way (the methods of the game's script objects), by its place in
/// the game's code. The watcher is told `key` as the id.
pub fn watch_address(key: u64, rva: usize, watcher: NativeWatcher) -> bool {
    let Some(base) = title_base() else { return false };
    watch_at(key, base + rva, watcher)
}

fn watch_at(id: u64, at: usize, watcher: NativeWatcher) -> bool {
    let watcher = watcher as *const () as usize;
    let mut used = lock(&WATCHING);
    if let Some(w) = WATCHED[..*used].iter().find(|w| w.id.load(Ordering::Relaxed) == id) {
        let free = |c: &AtomicUsize| c.compare_exchange(0, watcher, Ordering::AcqRel, Ordering::Acquire).is_ok();
        return w.watchers.iter().any(|c| c.load(Ordering::Relaxed) == watcher) || w.watchers.iter().any(free);
    }
    let Some(w) = WATCHED.get(*used) else { return false };
    w.id.store(id, Ordering::Relaxed);
    w.watchers[0].store(watcher, Ordering::Release);
    let ready = |original| {
        w.original.store(original, Ordering::Release);
        // The tick's own questions go past the hook.
        for own in [&FRAMES, &SCRIPT] {
            let _ = own.compare_exchange(at, original, Ordering::AcqRel, Ordering::Relaxed);
        }
    };
    // SAFETY: a native's handler, which takes one argument, and ours, which
    // takes that and its place in `WATCHED`.
    match unsafe { detour::hook(at, on_watched as *const () as usize, Some(*used), ready) } {
        Ok(()) => {
            *used += 1;
            true
        }
        Err(why) => {
            say(&format!("native {id:016x} can't be watched: {why}"));
            w.watchers[0].store(0, Ordering::Release);
            false
        }
    }
}

extern "C" fn on_watched(ctx: *mut NativeContext, slot: usize) {
    struct Call {
        watcher: usize,
        id: u64,
        ctx: *const NativeContext,
    }
    extern "C" fn tell(call: &Call, _: usize) {
        // SAFETY: a watcher given to `watch`, and the caller's own context.
        unsafe {
            let c = &*call.ctx;
            let ret = if c.retc > 0 { c.ret } else { std::ptr::null_mut() };
            std::mem::transmute::<usize, NativeWatcher>(call.watcher)(call.id, c.args, c.argc, ret);
        }
    }
    let w = &WATCHED[slot];
    run_handler(w.original.load(Ordering::Acquire), ctx);
    if stopped() || on_tick() {
        return;
    }
    for cell in &w.watchers {
        let watcher = cell.load(Ordering::Acquire);
        if watcher == 0 {
            continue;
        }
        let call = Call { watcher, id: w.id.load(Ordering::Relaxed), ctx };
        // SAFETY: `tell` with its own argument.
        if let Err(f) = unsafe { guard::call(tell as *const () as usize, &raw const call as usize, 0) } {
            cell.store(0, Ordering::Release);
            say(&format!("a watcher of native {:016x} faulted and was dropped: {}", call.id, describe(&f)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_there_most_often_ticks_once_a_frame() {
        let mut e = Elect::new();
        let mut ticks = Vec::new();
        for frame in 0..200 {
            // Script 7 calls twice a frame; 5 only now and then.
            for script in [5, 7, 7, 9] {
                if (script != 5 || frame % 10 == 0) && (script != 9 || frame > 3) && e.go(frame, script) {
                    ticks.push((frame, script));
                }
            }
        }
        assert!(ticks.iter().all(|t| t.1 == 7), "{ticks:?}");
        assert_eq!(ticks[0].0, 60);
        assert_eq!(ticks.len(), 140, "once every frame from then on");
    }

    #[test]
    fn another_script_takes_over_when_it_is_gone() {
        let mut e = Elect::new();
        assert_eq!((0..100).filter(|&f| e.go(f, 7)).count(), 40);
        let first = (100..400).find(|&f| e.go(f, 9)).expect("script 9 takes over");
        assert!((190..260).contains(&first), "{first}");
        assert!(e.go(first + 1, 9));
    }

    #[test]
    fn off_the_tick_no_native_is_called() {
        assert!(!on_tick());
        assert!(invoke(PLAYER_PED_ID, &[]).is_none());
        assert!(!exists(PLAYER_PED_ID));
    }

    #[test]
    fn a_fiber_runs_and_comes_back() {
        static RAN: AtomicU32 = AtomicU32::new(0);
        static HOME: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn body(_: *mut c_void) {
            loop {
                RAN.fetch_add(1, Ordering::SeqCst);
                // SAFETY: the fiber that switched here.
                unsafe { win::SwitchToFiber(HOME.load(Ordering::SeqCst) as *mut c_void) };
            }
        }
        // SAFETY: as in `round`.
        unsafe {
            let ours = win::CreateFiberEx(0, 1 << 20, 1, body, std::ptr::null_mut());
            for _ in 0..3 {
                let back = win::ConvertThreadToFiberEx(std::ptr::null_mut(), 1);
                assert_eq!(back, current_fiber());
                HOME.store(back as usize, Ordering::SeqCst);
                win::SwitchToFiber(ours);
                assert_ne!(win::ConvertFiberToThread(), 0);
            }
        }
        assert_eq!(RAN.load(Ordering::SeqCst), 3);
    }
}
