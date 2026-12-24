//! Scene watch (experimental): what the game's scripts do with anim scenes.
//!
//! A cutscene and an acted moment in the world are the same thing to the
//! game: an *anim scene*, made by one native from a name hash and then
//! driven through the methods of the script object it returns (put an
//! entity in a role, set a variable, load, start, stop, delete). Those
//! methods are not natives, but the game calls them the same way, so they
//! can be watched the same way, by their place in the game's code.
//!
//! This logs each of those calls a game script makes, with the scene's
//! handle, so one played cutscene shows what a guest's game would have to
//! be told to play it too. It changes nothing in the game.
//!
//! The places are for game 1.0.2.1. On another build the natives they are
//! checked against sit elsewhere, and nothing is watched.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use larp_mod_api::menu::Ui;
use larp_mod_api::{Args, Guid, Mod};

use crate::debug::dlog;
use crate::feature::{Feature, Frame};

/// The native that makes a scene: (name hash, flags, playback list hash, 0, 1).
const CREATE: u64 = 0x6e60_c14f_b119_6778;
/// The native that gives a scene a name other scripts find it by: (name hash, scene).
const PUBLISH: u64 = 0x5856_a33a_b305_c4eb;
/// The native that finds a scene by that name: (name hash).
const LOOKUP: u64 = 0x873f_10c9_063a_3585;

/// The keys the watcher is told for the scene object's methods.
const METHOD: u64 = 0xa5ce_0000_0000_0000;

/// A method of the scene object: its slot, its handler's place in the
/// game's code (1.0.2.1), what it does (or the hash of its name, where that
/// isn't known), and how many argument cells it takes after the object
/// itself. Not here: the methods that only ask something (scripts ask every
/// frame), and those that share a handler with an earlier one.
const METHODS: [(u64, usize, &str, usize); 62] = [
    (0, 0x19ab850, "load", 0),
    (5, 0x4bfd9b0, "method 49ff20ee", 2),
    (7, 0x169e870, "method 5e79de6b", 1),
    (8, 0x4bfdb10, "on event", 4),
    (9, 0x1984840, "method bd38aac3", 4),
    (10, 0x4bfdbb0, "method e4fdcc37", 2),
    (11, 0x59472b0, "method 50c24922", 3),
    (12, 0x4bfdc90, "method 27047652", 3),
    (13, 0x4bfdd20, "method a3aeac5d", 3),
    (14, 0x4bfddb0, "method 42983f89", 3),
    (17, 0x5e8f8b0, "method 29ae8495", 3),
    (18, 0x1993ed0, "method 05c25b1e", 3),
    (19, 0x1aaecf0, "method d4a083a8", 3),
    (20, 0x5e8f820, "method 733a3231", 3),
    (21, 0x4bfdfe0, "method 8b9977cc", 3),
    (22, 0x4bfe0e0, "delete", 3),
    (23, 0x4bfde50, "method 20adc784", 2),
    (24, 0x4bfdef0, "method 9cc32f9b", 2),
    (26, 0x4bfe460, "start", 0),
    (27, 0x13afc30, "method ea07a8bf", 0),
    (28, 0x4bfe530, "stop", 3),
    (29, 0x4bfe610, "method 373001af", 0),
    (41, 0x4bfef30, "method b1c726b1", 1),
    (43, 0x4bff010, "method c786fd08", 1),
    (48, 0x4bff370, "set origin", 5),
    (49, 0x4bff680, "method 1e99a6c1", 3),
    (51, 0x4bff840, "method 2ea70935", 3),
    (52, 0x4bff940, "method e5d8e303", 3),
    (53, 0x4bffa10, "method 764ae474", 0),
    (54, 0x5b732a0, "method fd5f3693", 0),
    (56, 0x4bffc30, "set entity for role", 4),
    (57, 0x4bffdb0, "method 86e46821", 2),
    (58, 0x4bfff30, "method c32612f0", 2),
    (59, 0x4c000b0, "method 85233d8b", 2),
    (60, 0x58ee600, "method 83a07e0c", 3),
    (61, 0x4c001f0, "method ab2d3910", 3),
    (62, 0x4c00330, "method c745c3d6", 3),
    (63, 0x4c00420, "set bool", 3),
    (65, 0x4c007b0, "method f57d94ad", 5),
    (66, 0x4c009c0, "method ac7627da", 5),
    (68, 0x1ada9f0, "method 2678b63b", 4),
    (70, 0x4c00ba0, "set int", 3),
    (72, 0x5bb5700, "set hash", 3),
    (74, 0x1b8a570, "method 8614bedb", 5),
    (75, 0x4c00d90, "method 83022e0c", 3),
    (79, 0x4c01010, "method b083e749", 3),
    (80, 0x4c01110, "method a7a4bc90", 2),
    (83, 0x4c01310, "method 9685ad17", 1),
    (87, 0x4c016e0, "method 7f293527", 0),
    (92, 0x4bfe2b0, "method d6fbcf25", 2),
    (93, 0x4bfe390, "method 749d3e24", 2),
    (94, 0x4c01a10, "method e7a0b3ad", 3),
    (95, 0x4c01b10, "method e6a5c56b", 3),
    (96, 0x4c01c00, "method 4de968b5", 3),
    (97, 0x5962c00, "method b7f5f410", 3),
    (98, 0x5962ca0, "method 969a7faf", 3),
    (99, 0x4c01cf0, "method 0a18e8c9", 3),
    (101, 0x4c01e00, "method 89167b0c", 4),
    (102, 0x4c01f10, "method 377e8aef", 4),
    (105, 0x4c02090, "method 2c1991d6", 2),
    (106, 0x2bbcfe0, "method 045cd628", 2),
    (107, 0x2bbae90, "method a8f7a777", 5),
];

/// Where a scene object keeps the scene's handle.
const HANDLE_AT: usize = 0x10;
/// The most calls kept between two frames.
const MOST: usize = 2048;

#[derive(Clone, Copy)]
struct Call {
    key: u64,
    args: [u64; 6],
    /// The scene's handle: from the object a method was called on, or from
    /// the object a native returned or was given.
    handle: Option<u64>,
}

static CALLS: Mutex<Vec<Call>> = Mutex::new(Vec::new());

/// The handle in the scene object at `object`, if that can be read.
fn handle_of(object: u64) -> Option<u64> {
    let at = (object as usize).checked_add(HANDLE_AT)?;
    // SAFETY: checked readable for the eight bytes read.
    (object != 0 && crate::host::readable(at, 8)).then(|| unsafe { (at as *const u64).read_unaligned() })
}

extern "C" fn on_call(key: u64, args: *const u64, argc: i32, ret: *const u64) {
    let mut call = Call { key, args: [0; 6], handle: None };
    if !args.is_null() {
        for (i, cell) in call.args.iter_mut().enumerate().take(argc.max(0) as usize) {
            // SAFETY: the host layer hands over `argc` cells of the script's call.
            *cell = unsafe { args.add(i).read_unaligned() };
        }
    }
    call.handle = match key {
        // SAFETY: a result cell, when there is one.
        CREATE | LOOKUP if !ret.is_null() => handle_of(unsafe { ret.read_unaligned() }),
        PUBLISH => handle_of(call.args[1]),
        k if k & METHOD == METHOD => handle_of(call.args[0]),
        _ => None,
    };
    if let Ok(mut calls) = CALLS.lock()
        && calls.len() < MOST
    {
        calls.push(call);
    }
}

/// A call as one line of the log.
fn line(c: &Call) -> String {
    let handle = c.handle.map_or("?".to_owned(), |h| format!("{h:016x}"));
    let cells = |from: usize, n: usize| c.args[from..(from + n).min(6)].iter().map(|a| format!("{a:x}")).collect::<Vec<_>>().join(" ");
    match c.key {
        CREATE => format!("create name {:08x} flags {:x} list {:08x} ({} {}) -> scene {handle}", c.args[0] as u32, c.args[1], c.args[2] as u32, c.args[3], c.args[4]),
        PUBLISH => format!("publish scene {handle} as {:08x}", c.args[0] as u32),
        LOOKUP => format!("look up {:08x} -> scene {handle}", c.args[0] as u32),
        k => match METHODS.iter().find(|(slot, ..)| METHOD | slot == k) {
            Some((slot, _, what, n)) => format!("scene {handle}: {what} (v{slot}){}{}", if *n > 0 { " " } else { "" }, cells(1, *n)),
            None => format!("? {k:016x} {}", cells(0, 6)),
        },
    }
}

/// A scene as the scripts set it up: enough to set up another like it.
#[derive(Clone, Debug, Default, PartialEq)]
struct Scene {
    handle: u64,
    name: u32,
    flags: u64,
    list: u32,
    /// Role, the entity's two cells, the last argument.
    roles: Vec<(u32, [u64; 2], u64)>,
    /// Variable, value, the last argument.
    hashes: Vec<(u32, u32, u64)>,
    /// The five cells of `set origin`: position (two), rotation (two), order.
    origin: Option<[u64; 5]>,
    loaded: bool,
    started: bool,
}

impl Scene {
    /// Takes in a call on this scene.
    fn take(&mut self, c: &Call) {
        match c.key & !METHOD {
            0 => self.loaded = true,
            26 => self.started = true,
            48 => self.origin = Some([c.args[1], c.args[2], c.args[3], c.args[4], c.args[5]]),
            56 => {
                self.roles.retain(|r| r.0 != c.args[1] as u32);
                self.roles.push((c.args[1] as u32, [c.args[2], c.args[3]], c.args[4]));
            }
            72 => {
                self.hashes.retain(|h| h.0 != c.args[1] as u32);
                self.hashes.push((c.args[1] as u32, c.args[2] as u32, c.args[3]));
            }
            _ => {}
        }
    }
}

/// The scene methods' own code (not their handlers): each takes the
/// scene's handle first. For game 1.0.2.1.
mod inner {
    pub const LOAD: usize = 0x19a_b8d0;
    pub const IS_LOADED: usize = 0x4bf_d720;
    pub const START: usize = 0x4bf_e420;
    pub const IS_RUNNING: usize = 0x4bf_e690;
    pub const DELETE: usize = 0x4bf_e070;
    pub const SET_ORIGIN: usize = 0x4bf_f300;
    pub const SET_ENTITY: usize = 0x4bf_fb60;
    pub const SET_HASH: usize = 0x1db_c6b0;
    /// Finds a scene by the low half of its handle.
    pub const FIND: usize = 0x4ed_a870;
    /// Has a scene hold itself: one that nothing holds is ended on the
    /// game's next pass over them. The script native has the script it is
    /// called in hold a scene; the mod is a guest in somebody else's.
    pub const HOLD: usize = 0x14a_4810;
    /// Has it let go of itself again (it also does when it has ended).
    pub const LET_GO: usize = 0x315_b0a0;
}

/// What HOLD and LET_GO take: the scene's id, eight bytes in.
#[repr(C)]
struct SceneRef {
    _table: usize,
    id: u32,
    high: u32,
    _more: u64,
}

impl SceneRef {
    fn of(handle: u64) -> Self {
        SceneRef { _table: 0, id: handle as u32, high: (handle >> 32) as u32, _more: 0 }
    }
}

/// What the game has on a scene: see [`Seen::line`].
#[derive(Clone, Copy, Debug, PartialEq)]
struct Seen {
    state: u32,
    flags: u32,
    held: i32,
    holds_itself: u8,
    asked: [u8; 4],
    ended_by_clock: u8,
    ending: u8,
    list: u32,
}

impl Seen {
    /// The scene with `handle` as it is now; none when the game has no such
    /// scene any more.
    fn now(base: usize, handle: u64) -> Option<Self> {
        let mut at = 0usize;
        // SAFETY: the game's own lookup, as its methods call it; it takes
        // its lock itself and writes the scene's address, or 0.
        unsafe {
            let find: extern "C" fn(*mut usize, u32, u8) -> *mut usize = std::mem::transmute(base + inner::FIND);
            find(&mut at, handle as u32, 1);
        }
        const LAST: usize = 0xb1a;
        if at == 0 || !crate::host::readable(at, LAST) {
            return None;
        }
        // SAFETY: checked readable up to the last of these.
        unsafe {
            let u32_at = |o: usize| ((at + o) as *const u32).read_unaligned();
            let u8_at = |o: usize| ((at + o) as *const u8).read();
            Some(Seen {
                state: u32_at(0x43c),
                flags: u32_at(0x48),
                held: u32_at(0x54) as i32,
                holds_itself: u8_at(0x58),
                asked: [u8_at(0x494), u8_at(0x495), u8_at(0x496) & !1, u8_at(0x497) & !8],
                ended_by_clock: u8_at(0x7fd),
                ending: u8_at(0xb19),
                list: u32_at(0x9a8),
            })
        }
    }

    fn state_name(state: u32) -> &'static str {
        match state {
            0 | 1 => "made",
            2 => "finding its data",
            3 => "not asked to load",
            4 => "loading",
            5 => "ready",
            6..=8 => "playing",
            9 => "at its end",
            10 => "over",
            _ => "?",
        }
    }

    fn line(&self) -> String {
        format!(
            "state {} ({}), held by {} (itself {}), asked {:02x?}, flags {:08x}, clock end {:02x}, being ended {}, list {:08x}",
            self.state,
            Self::state_name(self.state),
            self.held,
            self.holds_itself,
            self.asked,
            self.flags,
            self.ended_by_clock,
            self.ending,
            self.list
        )
    }

    /// Whether it can be started.
    fn ready(&self) -> bool {
        self.state == 5
    }

    fn over(&self) -> bool {
        self.state == 10
    }
}

/// Scenes remembered, newest last.
const KEPT: usize = 256;
/// How long a scene made again is given to load before it is given up.
const LOAD_FOR: Duration = Duration::from_secs(15);
/// A scene made again is deleted after this, still running or not.
const PLAY_LONGEST: Duration = Duration::from_secs(120);

/// A scene the mod made itself, from one a script made.
struct Again {
    handle: u64,
    name: u32,
    made: Instant,
    started: Option<Instant>,
    /// Set once it is ready, as the scripts do.
    hashes: Vec<(u32, u32, u64)>,
    /// What was last logged of it; the inner one is none once it is gone.
    seen: Option<Option<Seen>>,
}

/// A vector as the game's own code takes it: four floats, on a 16-byte
/// boundary (it is read with instructions that fault on any other).
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Float4([f32; 4]);

/// A script's vector (x and y in one cell, z in the next) as a [`Float4`].
fn float4(cells: [u64; 2]) -> Float4 {
    Float4([f32::from_bits(cells[0] as u32), f32::from_bits((cells[0] >> 32) as u32), f32::from_bits(cells[1] as u32), 0.0])
}

#[derive(Default)]
pub struct SceneWatch {
    scenes: Vec<Scene>,
    want_again: Option<Option<u32>>,
    again: Option<Again>,
    on: bool,
    /// How many of the natives and methods are watched; none before the first try.
    watched: Option<(usize, usize)>,
    seen: u64,
    dropped: bool,
}

impl SceneWatch {
    /// Makes `scene` again and loads it: the scene native, then the
    /// methods' own code with the new scene's handle. Its entities are the
    /// ones the script used, so they must still be there.
    fn make_again(&mut self, m: &Mod, scene: &Scene) -> Result<String, String> {
        let base = crate::host::title_base().ok_or("the game's code isn't where it is known (another build?)")?;
        let gone = scene.roles.iter().filter(|r| !crate::world::exists(m, Guid { low: r.1[0], high: r.1[1] })).count();
        if gone > 0 {
            return Err(format!("{gone} of its {} entities are gone", scene.roles.len()));
        }
        let made = m.call(CREATE, &Args::new().uint(scene.name).u64(scene.flags).uint(scene.list).int(0).int(1)).ok_or("the scene native could not be called")?;
        let handle = handle_of(made.0[0]).filter(|h| *h != 0).ok_or("the scene native gave no scene")?;
        // SAFETY: the game's own functions at their places in this build
        // (checked by `title_base`), called as its handlers call them, on
        // the game's script thread.
        unsafe {
            let set_entity: extern "C" fn(u64, u32, *const [u64; 2], i32) -> i32 = std::mem::transmute(base + inner::SET_ENTITY);
            let set_origin: extern "C" fn(u64, *const Float4, *const Float4, i32) = std::mem::transmute(base + inner::SET_ORIGIN);
            let load: extern "C" fn(u64) = std::mem::transmute(base + inner::LOAD);
            let hold: extern "C" fn(*const SceneRef) = std::mem::transmute(base + inner::HOLD);
            if Seen::now(base, handle).is_none() {
                return Err(format!("the game has no scene {handle:016x} right after making it"));
            }
            hold(&SceneRef::of(handle));
            load(handle);
            for (role, entity, last) in &scene.roles {
                let said = set_entity(handle, *role, entity, *last as i32);
                dlog!(Info, "scenes", "again: role {role:08x} = {:x} {:x}: {}", entity[0], entity[1], if said == 1 { "refused".to_owned() } else { format!("taken ({said})") });
            }
            if let Some(o) = scene.origin {
                let (pos, rot) = (float4([o[0], o[1]]), float4([o[2], o[3]]));
                set_origin(handle, &pos, &rot, o[4] as i32);
            }
        }
        self.again = Some(Again { handle, name: scene.name, made: Instant::now(), started: None, hashes: scene.hashes.clone(), seen: None });
        Ok(format!("scene {:08x} made again as {handle:016x} with {} entities: loading", scene.name, scene.roles.len()))
    }

    /// Starts the scene made again once it is ready, logs what becomes of
    /// it, and deletes it when it is over.
    fn run_again(&mut self) {
        let Some(a) = self.again.as_mut() else { return };
        let Some(base) = crate::host::title_base() else { return };
        let now = Instant::now();
        let seen = Seen::now(base, a.handle);
        if a.seen != Some(seen) {
            a.seen = Some(seen);
            let at = now.saturating_duration_since(a.made).as_secs_f32();
            dlog!(Info, "scenes", "again: {at:.2} s: {}", seen.map_or("gone".to_owned(), |s| s.line()));
        }
        let Some(seen) = seen else {
            self.again = None;
            return;
        };
        let why = match a.started {
            None if seen.ready() => {
                // SAFETY: as in `make_again`.
                unsafe {
                    let set_hash: extern "C" fn(u64, u32, u32, bool) -> i32 = std::mem::transmute(base + inner::SET_HASH);
                    let is_loaded: extern "C" fn(u64) -> bool = std::mem::transmute(base + inner::IS_LOADED);
                    let start: extern "C" fn(u64) = std::mem::transmute(base + inner::START);
                    if !is_loaded(a.handle) {
                        return;
                    }
                    for (name, value, last) in &a.hashes {
                        set_hash(a.handle, *name, *value, *last != 0);
                    }
                    start(a.handle);
                }
                a.started = Some(now);
                dlog!(Info, "scenes", "again: scene {:08x} started", a.name);
                return;
            }
            _ if seen.over() => "it is over",
            None if now.saturating_duration_since(a.made) >= LOAD_FOR => "it never loaded",
            Some(t) if now.saturating_duration_since(t) >= PLAY_LONGEST => "it has played long enough",
            _ => return,
        };
        dlog!(Info, "scenes", "again: scene {:08x} deleted: {why}", a.name);
        // SAFETY: as in `make_again`; the scene was found just now, which
        // LET_GO needs.
        unsafe {
            let let_go: extern "C" fn(*const SceneRef) = std::mem::transmute(base + inner::LET_GO);
            let delete: extern "C" fn(u64, bool, bool, bool) = std::mem::transmute(base + inner::DELETE);
            let_go(&SceneRef::of(a.handle));
            delete(a.handle, true, true, true);
        }
        self.again = None;
    }

    /// Whether the game says a scene is loaded and running.
    fn state(handle: u64) -> Option<(bool, bool)> {
        let base = crate::host::title_base()?;
        // SAFETY: as in `make_again`.
        unsafe {
            let is_loaded: extern "C" fn(u64) -> bool = std::mem::transmute(base + inner::IS_LOADED);
            let is_running: extern "C" fn(u64) -> bool = std::mem::transmute(base + inner::IS_RUNNING);
            Some((is_loaded(handle), is_running(handle)))
        }
    }

    fn work(&mut self, m: &Mod) {
        if let Some(which) = self.want_again.take() {
            let scene = match which {
                Some(name) => self.scenes.iter().rev().find(|s| s.name == name).cloned(),
                None => self.scenes.iter().rev().find(|s| s.started).cloned(),
            };
            let said = match (scene, self.again.is_some()) {
                (_, true) => Err("one is being played again already".to_owned()),
                (None, _) => Err("no such scene was seen".to_owned()),
                (Some(s), _) => self.make_again(m, &s),
            };
            dlog!(Info, "scenes", "again: {said:?}");
        }
        self.run_again();
        if !self.on {
            return;
        }
        if self.watched.is_none() && crate::host::active() {
            let natives = [CREATE, PUBLISH, LOOKUP].into_iter().filter(|id| crate::host::watch_native(*id, on_call)).count();
            let methods = METHODS.iter().filter(|(slot, rva, ..)| crate::host::watch_address(METHOD | slot, *rva, on_call)).count();
            self.watched = Some((natives, methods));
            dlog!(Info, "scenes", "watching {natives} of 3 scene natives and {methods} of {} scene methods (game code at {:x?})", METHODS.len(), crate::host::title_base());
        }
        let calls = match CALLS.lock() {
            Ok(mut c) => std::mem::take(&mut *c),
            Err(_) => return,
        };
        if calls.len() >= MOST && !self.dropped {
            self.dropped = true;
            dlog!(Warn, "scenes", "more than {MOST} scene calls in a frame: some were not kept");
        }
        for c in &calls {
            // The mod's own scene is not one to learn from.
            if self.again.as_ref().is_some_and(|a| c.handle == Some(a.handle)) {
                continue;
            }
            if let Some(handle) = c.handle {
                if c.key == CREATE {
                    self.scenes.retain(|s| s.handle != handle);
                    if self.scenes.len() >= KEPT {
                        self.scenes.remove(0);
                    }
                    self.scenes.push(Scene { handle, name: c.args[0] as u32, flags: c.args[1], list: c.args[2] as u32, ..Scene::default() });
                } else if c.key & METHOD == METHOD
                    && let Some(s) = self.scenes.iter_mut().rev().find(|s| s.handle == handle)
                {
                    s.take(c);
                }
            }
            self.seen += 1;
            dlog!(Info, "scenes", "{}", line(c));
        }
    }

    fn status(&self) -> String {
        match (self.on, self.watched) {
            (false, _) => "off".into(),
            (true, None) => "on: not watching yet".into(),
            (true, Some((n, m))) => format!("on: {n} natives and {m} methods watched, {} calls seen", self.seen),
        }
    }
}

impl Feature for SceneWatch {
    fn name(&self) -> &'static str {
        "scenes"
    }

    fn step(&mut self, m: &Mod, _f: &Frame) -> Option<(String, bool)> {
        self.work(m);
        None
    }

    fn idle(&mut self, m: &Mod, _me: Option<Guid>) {
        self.work(m);
    }

    fn menu(&mut self, ui: &mut Ui, _connected: bool) {
        ui.submenu("Scene watch (experimental)", |ui| {
            ui.toggle("Log what scripts do with scenes", &mut self.on);
            ui.info("State", self.status());
        });
    }

    fn command(&mut self, words: &[&str]) -> Option<Result<String, String>> {
        let ["scenes", rest @ ..] = words else {
            return None;
        };
        Some(match rest {
            [] | ["status"] => Ok(self.status()),
            ["on"] => {
                self.on = true;
                Ok("scene watch on: each scene call a game script makes goes to the log".into())
            }
            ["off"] => {
                self.on = false;
                Ok("scene watch off (the hooks stay; nothing is logged)".into())
            }
            ["list"] => Ok(self.scenes.iter().rev().filter(|s| s.started).take(12).map(|s| format!("{:08x} ({} entities, flags {:x}, {:?})", s.name, s.roles.len(), s.flags, Self::state(s.handle))).collect::<Vec<_>>().join(", ")),
            ["again"] => {
                self.want_again = Some(None);
                Ok("playing the last scene a script started again (see the log)".into())
            }
            ["again", name] => match u32::from_str_radix(name.trim_start_matches("0x"), 16) {
                Ok(name) => {
                    self.want_again = Some(Some(name));
                    Ok(format!("playing scene {name:08x} again (see the log)"))
                }
                Err(_) => Err("the scene's name is its hash, in hex".into()),
            },
            _ => Err("scenes [status | on | off | list | again [name hash]]".into()),
        })
    }

    fn describe(&self) -> String {
        format!("scene watch {}", self.status())
    }

    fn experimental(&self) -> bool {
        true
    }

    fn kept(&self) -> Vec<(&'static str, String)> {
        vec![("scene_watch", if self.on { "on" } else { "off" }.into())]
    }

    fn restore(&mut self, key: &str, value: &str) {
        if key == "scene_watch" {
            self.on = value == "on";
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_read_as_lines() {
        let create = Call { key: CREATE, args: [0x1234_5678, 0x220, 0x9abc_def0, 0, 1, 0], handle: Some(0x42) };
        assert_eq!(line(&create), "create name 12345678 flags 220 list 9abcdef0 (0 1) -> scene 0000000000000042");
        let start = Call { key: METHOD | 26, args: [0x7000, 0, 0, 0, 0, 0], handle: Some(0x42) };
        assert_eq!(line(&start), "scene 0000000000000042: start (v26)");
        let role = Call { key: METHOD | 56, args: [0x7000, 0xaa, 0x1, 0x2, 0, 0], handle: None };
        assert_eq!(line(&role), "scene ?: set entity for role (v56) aa 1 2 0");
    }

    #[test]
    fn each_method_has_its_own_key_and_place() {
        let mut slots: Vec<u64> = METHODS.iter().map(|m| m.0).collect();
        let mut places: Vec<usize> = METHODS.iter().map(|m| m.1).collect();
        slots.dedup();
        places.sort_unstable();
        places.dedup();
        assert_eq!((slots.len(), places.len()), (METHODS.len(), METHODS.len()));
    }

    #[test]
    fn a_scene_remembers_how_it_was_set_up() {
        let mut s = Scene { handle: 0x42, name: 0x1234_5678, ..Scene::default() };
        let on = |slot: u64, args: [u64; 6]| Call { key: METHOD | slot, args, handle: Some(0x42) };
        s.take(&on(56, [0x7000, 0xaa, 1, 2, 0, 0]));
        s.take(&on(56, [0x7000, 0xbb, 3, 4, 0, 0]));
        // The same role again: the later entity is the one.
        s.take(&on(56, [0x7000, 0xaa, 5, 6, 0, 0]));
        s.take(&on(72, [0x7000, 0xc1, 0xd1, 0, 0, 0]));
        s.take(&on(48, [0x7000, 10, 11, 12, 13, 2]));
        s.take(&on(0, [0x7000, 0, 0, 0, 0, 0]));
        assert!(s.loaded && !s.started);
        s.take(&on(26, [0x7000, 0, 0, 0, 0, 0]));
        assert!(s.started);
        assert_eq!(s.roles, vec![(0xbb, [3, 4], 0), (0xaa, [5, 6], 0)]);
        assert_eq!(s.hashes, vec![(0xc1, 0xd1, 0)]);
        assert_eq!(s.origin, Some([10, 11, 12, 13, 2]));
    }

    #[test]
    fn a_scene_reference_has_the_low_half_of_the_handle_eight_bytes_in() {
        let r = SceneRef::of(0x1234_5678_0000_010b);
        assert_eq!((std::mem::offset_of!(SceneRef, id), r.id, r.high), (8, 0x10b, 0x1234_5678));
    }

    #[test]
    fn a_script_vector_is_x_and_y_in_one_cell_and_z_in_the_next() {
        let cells = [(1.5f32.to_bits() as u64) | ((2.5f32.to_bits() as u64) << 32), 3.5f32.to_bits() as u64];
        assert_eq!(float4(cells), Float4([1.5, 2.5, 3.5, 0.0]));
        assert_eq!(std::mem::align_of::<Float4>(), 16);
    }
}
