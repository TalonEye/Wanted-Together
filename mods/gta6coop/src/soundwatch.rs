//! Sound relay, step one (an experiment): what the game's scripts ask of
//! its sound, written down, and asked again on command.
//!
//! The aim is for a guest who watches the host's mission to hear it: the
//! host's game tells the guest's each thing a script asked of the sound
//! (a line of speech, a conversation, a music cue), and the guest's game,
//! which has the same files, is asked the same. Before any of that can be
//! sent, two things have to be known, and this module finds them out in
//! one game:
//!
//! - **what the scripts ask** (`sound watch on`): each call a game script
//!   makes to a sound native that *does* something is logged with its
//!   arguments, and, where an argument is a pointer to a block the script
//!   filled in (the speech natives), the first words of that block. VODKA
//!   only: it needs the host layer's native watcher (`host/run.rs`).
//! - **whether asking again plays it** (`sound replay [n]`): the same
//!   native is called with the same arguments, the block copied back. If a
//!   line is heard a second time, the guest's game can be asked too.
//!
//! `sound list` shows the calls kept (newest first, numbered for
//! `replay`); `sound` or `sound status` says how many were seen.
//!
//! **The wide sweep** (`sound wide on`): the calls that start a scripted
//! conversation or a music cue were not among the named natives seen in
//! play, so they are among the unnamed ones. The game's sound natives sit
//! together in its code (their handlers run from
//! `_STOP_ALL_SCRIPTED_CONVERSIONS` to `RESTART_SCRIPTED_CONVERSATION`),
//! with some of other groups between. With the sweep on, every unnamed
//! native in that stretch is watched too, and logged with its place in the
//! code and the arguments it reads. One that a script calls more than
//! [`NOISY`] times a second is a question, not a doing: it is muted for
//! the rest of the game, and named once in the log.
//!
//! **Moments** (`sound moments`, `sound moment [n]`, and the menu): one
//! thing heard is many calls (a conversation is made, given its speakers,
//! loaded and started over a second or so), so the calls are gathered into
//! moments: runs of calls with less than [`GAP`] of quiet between them,
//! leaving out the unnamed natives a script asks again and again (more than
//! [`CHATTY`] times this game: questions) and the same call made twice.
//! Asking a moment again makes its calls in order, each as long after the
//! first as it was when the script made them.
//!
//! A replay can crash the game: an argument may be a handle or a pointer
//! that no longer means anything (a conversation that ended, a string the
//! script has since let go). It only ever runs when typed.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use larp_mod_api::menu::Ui;
use larp_mod_api::{Args, Guid, Mod, catalog, natives};

use crate::debug::dlog;
use crate::feature::{Feature, Frame};

/// Argument cells kept of each call.
const MAX_SLOTS: usize = 10;
/// Words kept of a block an argument points at.
const BLOB_WORDS: usize = 8;
/// Calls waiting to be logged; more than this in a frame are counted, not kept.
const QUEUE_MAX: usize = 256;
/// Calls kept for `list` and `replay`.
const KEEP: usize = 64;
/// Lines logged a second at most; the rest are counted.
const LINES_A_SECOND: u32 = 40;
/// Calls kept with their time, for moments.
const KEEP_TIMED: usize = 600;
/// Quiet this long ends a moment.
const GAP: Duration = Duration::from_millis(2500);
/// An unnamed native called more often than this in a game is a question.
const CHATTY: u32 = 20;
/// Moments offered in the menu.
const OFFERED: usize = 6;
/// Calls a second past which a native of the wide sweep is muted.
const NOISY: u32 = 12;
/// Natives the wide sweep can count apart.
const BUCKETS: usize = 1024;

/// Blocks kept of one call.
const MAX_BLOBS: usize = 2;

/// A block an argument pointed at: the argument's cell, and its first words.
type Blob = (usize, [u64; BLOB_WORDS]);

/// One call a script made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Call {
    id: u64,
    argc: usize,
    args: [u64; MAX_SLOTS],
    ret: Option<u64>,
    blobs: [Option<Blob>; MAX_BLOBS],
}

/// The cell each argument of a native begins at, with its letter in the
/// catalogue (`i f b q`: one cell; `v`, an entity or a vector: two).
fn cells(signature: &'static str) -> impl Iterator<Item = (usize, &'static str)> {
    signature.split_whitespace().scan(0, |at, letter| {
        let cell = *at;
        *at += if letter == "v" { 2 } else { 1 };
        Some((cell, letter))
    })
}

/// The cells of a native's 64-bit arguments (`q`): where a script hands
/// over a pointer to a block of its own, to be read or written.
fn pointer_cells(id: u64) -> impl Iterator<Item = usize> {
    catalog::info(id).into_iter().flat_map(|i| cells(i.args)).filter(|(_, letter)| *letter == "q").map(|(cell, _)| cell)
}

/// The cells its 16-byte arguments (`v`) begin at.
fn pair_cells(id: u64) -> impl Iterator<Item = usize> {
    catalog::info(id).into_iter().flat_map(|i| cells(i.args)).filter(|(_, letter)| *letter == "v").map(|(cell, _)| cell)
}

static ON: AtomicBool = AtomicBool::new(false);
static DROPPED: AtomicU32 = AtomicU32::new(0);
static QUEUE: Mutex<VecDeque<Call>> = Mutex::new(VecDeque::new());
/// Calls this second by each native (by [`bucket`]), and those muted.
static COUNTS: [AtomicU32; BUCKETS] = [const { AtomicU32::new(0) }; BUCKETS];
static MUTED: [AtomicBool; BUCKETS] = [const { AtomicBool::new(false) }; BUCKETS];

/// Where a native is counted. Two may share a place: both are then muted
/// when one is noisy, which loses a doing only if it sits with a question.
fn bucket(id: u64) -> usize {
    (id.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54) as usize % BUCKETS
}

/// The unnamed natives among the sound ones in the game's code.
fn unnamed_among_the_sound() -> Vec<u64> {
    let sound: Vec<u32> = natives::ALL.iter().filter(|(group, ..)| *group == "AUDIO").filter_map(|(_, _, id)| catalog::info(*id)).map(|i| i.rva).collect();
    let (Some(first), Some(last)) = (sound.iter().min(), sound.iter().max()) else { return Vec::new() };
    catalog::CATALOG.iter().filter(|i| (*first..=*last).contains(&i.rva) && !i.stub && natives::name_of(i.hash).is_none()).map(|i| i.hash).collect()
}

/// A sound native that does something, by its name: the questions
/// (`IS_...`, `GET_...`) are asked every frame and change nothing.
fn does_something(name: &str) -> bool {
    let name = name.trim_start_matches('_');
    !["IS_", "GET_", "DOES_", "AUDIO_IS_"].iter().any(|q| name.starts_with(q))
}

/// The sound natives to watch.
fn wanted() -> impl Iterator<Item = (&'static str, u64)> {
    natives::ALL.iter().filter(|(group, name, _)| *group == "AUDIO" && does_something(name)).map(|(_, name, id)| (*name, *id))
}

/// An address a script's block could be at: in user space, and aligned.
fn could_be_a_block(at: u64) -> bool {
    (0x1_0000..0x7fff_ffff_0000).contains(&at) && at.is_multiple_of(8)
}

/// Told of each watched call, on the game thread that made it: copies what
/// it was given and returns.
extern "C" fn on_call(id: u64, args: *const u64, argc: i32, ret: *const u64) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    if natives::name_of(id).is_none() {
        let b = bucket(id);
        if MUTED[b].load(Ordering::Relaxed) {
            return;
        }
        if COUNTS[b].fetch_add(1, Ordering::Relaxed) >= NOISY {
            MUTED[b].store(true, Ordering::Relaxed);
            return;
        }
    }
    let argc = if args.is_null() { 0 } else { usize::try_from(argc).unwrap_or(0).min(MAX_SLOTS) };
    let mut call = Call { id, argc, args: [0; MAX_SLOTS], ret: None, blobs: [None; MAX_BLOBS] };
    for (i, cell) in call.args.iter_mut().enumerate().take(argc) {
        // SAFETY: the call's own arguments, `argc` of them.
        *cell = unsafe { args.add(i).read_unaligned() };
    }
    if !ret.is_null() {
        // SAFETY: the call's own first result cell.
        call.ret = Some(unsafe { ret.read_unaligned() });
    }
    let pointers = pointer_cells(id).filter(|cell| *cell < argc && could_be_a_block(call.args[*cell]));
    for (kept, cell) in pointers.take(MAX_BLOBS).enumerate() {
        let at = call.args[cell];
        let mut blob = [0; BLOB_WORDS];
        for (i, word) in blob.iter_mut().enumerate() {
            // SAFETY: a block of the script's own, handed over for this call.
            // One shorter than this ends inside the script's memory; should
            // it not, the host layer catches the fault and drops the watcher.
            *word = unsafe { (at as *const u64).add(i).read_unaligned() };
        }
        call.blobs[kept] = Some((cell, blob));
    }
    match QUEUE.try_lock() {
        Ok(mut q) if q.len() < QUEUE_MAX => q.push_back(call),
        _ => {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// A native's name, or for an unnamed one its hash, where its handler is
/// in the game's code and the arguments it reads.
fn name_of(id: u64) -> String {
    match (natives::name_of(id), catalog::info(id)) {
        (Some(name), _) => name.to_owned(),
        (None, Some(i)) => format!("{id:016x}@{:x}[{}]", i.rva, i.args),
        (None, None) => format!("{id:016x}"),
    }
}

/// A call as a line of the log.
fn line(c: &Call) -> String {
    let mut s = format!("{} (", name_of(c.id));
    for (i, a) in c.args[..c.argc].iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(&format!("{a:x}"));
    }
    s.push(')');
    if let Some(r) = c.ret {
        s.push_str(&format!(" -> {r:x}"));
    }
    for (cell, b) in c.blobs.iter().flatten() {
        // The first block is the one the speech natives are read by.
        s.push_str(if *cell == c.blobs[0].map_or(usize::MAX, |b| b.0) { " block" } else { " and block" });
        for w in b {
            s.push_str(&format!(" {w:x}"));
        }
    }
    s
}

/// Where each moment begins and ends in calls made at `times` (seconds,
/// rising): a new one starts after `gap` of quiet.
fn moments_of(times: &[f64], gap: f64) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut from = 0;
    for i in 1..=times.len() {
        if i == times.len() || times[i] - times[i - 1] >= gap {
            out.push(from..i);
            from = i;
        }
    }
    out
}

/// A moment: its calls, each with how long after the first it was made.
#[derive(Clone, Debug)]
struct Moment {
    at: Instant,
    calls: Vec<(Duration, Call)>,
}

impl Moment {
    /// What it is, for the menu: the named natives in it, or how many calls.
    fn label(&self) -> String {
        let mut names: Vec<&str> = self.calls.iter().filter_map(|(_, c)| natives::name_of(c.id)).collect();
        names.dedup();
        names.truncate(2);
        let named = names.iter().map(|n| n.trim_start_matches('_').to_ascii_lowercase().replace('_', " ")).collect::<Vec<_>>().join(", ");
        if named.is_empty() { format!("{} unnamed calls", self.calls.len()) } else { format!("{} calls: {named}", self.calls.len()) }
    }
}

/// A moment being asked again: when it began, and the next call to make.
struct Job {
    began: Instant,
    moment: Moment,
    next: usize,
}

/// What `sound ...` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    Status,
    Watch(bool),
    Wide(bool),
    List,
    Replay(usize),
    Moments,
    Moment(usize),
}

fn parse(words: &[&str]) -> Result<Ask, String> {
    Ok(match words {
        [] | ["status"] => Ask::Status,
        ["watch", "on"] => Ask::Watch(true),
        ["watch", "off"] => Ask::Watch(false),
        ["wide", "on"] => Ask::Wide(true),
        ["wide", "off"] => Ask::Wide(false),
        ["list"] => Ask::List,
        ["replay"] => Ask::Replay(1),
        ["replay", n] => Ask::Replay(n.parse().ok().filter(|n| *n >= 1).ok_or("sound replay <number from sound list, 1 is the newest>")?),
        ["moments"] => Ask::Moments,
        ["moment"] => Ask::Moment(1),
        ["moment", n] => Ask::Moment(n.parse().ok().filter(|n| *n >= 1).ok_or("sound moment <number from sound moments, 1 is the newest>")?),
        _ => return Err("sound [status | watch on|off | wide on|off | moments | moment [n] | list | replay [n]]".into()),
    })
}

#[derive(Default)]
pub struct SoundWatch {
    /// The saved switch.
    on: bool,
    /// The natives are hooked (it is done once and stays).
    hooked: bool,
    /// The wide sweep: its saved switch, whether its natives are hooked,
    /// how many are, and how many were muted as noisy.
    wide: bool,
    wide_hooked: bool,
    wide_watching: u32,
    muted: u32,
    /// How many could be watched, and how many could not.
    watching: u32,
    refused: u32,
    /// The newest calls, newest last.
    kept: VecDeque<Call>,
    seen: u64,
    replayed: u32,
    /// A replay asked for, to run on the next frame.
    replay: Option<usize>,
    /// The newest calls with when they were made, and how often each
    /// native was called this game.
    timed: VecDeque<(Instant, Call)>,
    counts: HashMap<u64, u32>,
    /// This player's ped, as last seen.
    me: Option<Guid>,
    /// A moment asked for, and the one being asked again.
    moment: Option<usize>,
    job: Option<Job>,
    /// The second being counted, and the lines logged in it.
    second: Option<Instant>,
    lines: u32,
    unlogged: u32,
}

impl SoundWatch {
    fn hook(&mut self) {
        if self.hooked {
            return;
        }
        self.hooked = true;
        if !crate::host::active() {
            dlog!(Warn, "sound", "watching needs the mod's own host (VODKA): this runner gives no way to see a script's calls");
            return;
        }
        for (name, id) in wanted() {
            if crate::host::watch_native(id, on_call) {
                self.watching += 1;
            } else {
                self.refused += 1;
                dlog!(Info, "sound", "{name} can't be watched (not in this game, or its code is not understood)");
            }
        }
        dlog!(Info, "sound", "watching {} sound natives ({} could not be)", self.watching, self.refused);
    }

    fn hook_wide(&mut self) {
        if self.wide_hooked || !crate::host::active() {
            return;
        }
        self.wide_hooked = true;
        let all = unnamed_among_the_sound();
        let mut refused = 0;
        for id in &all {
            if crate::host::watch_native(*id, on_call) {
                self.wide_watching += 1;
            } else {
                refused += 1;
            }
        }
        dlog!(Info, "sound", "wide sweep: watching {} unnamed natives among the sound ones ({refused} could not be)", self.wide_watching);
    }

    /// Starts a new second of counting, and names the natives muted in the last.
    fn new_second(&mut self) {
        for (b, count) in COUNTS.iter().enumerate() {
            let n = count.swap(0, Ordering::Relaxed);
            if n > NOISY && MUTED[b].load(Ordering::Relaxed) {
                self.muted += 1;
                let who: Vec<String> = catalog::CATALOG.iter().filter(|i| bucket(i.hash) == b && natives::name_of(i.hash).is_none()).map(|i| format!("{:016x}", i.hash)).collect();
                dlog!(Info, "sound", "wide sweep: muted as noisy (a question, asked every frame): {}", who.join(" or "));
            }
        }
    }

    /// Logs and keeps what the scripts asked since the last frame, and runs
    /// a replay that was asked for.
    fn run(&mut self, m: &Mod, me: Option<Guid>) {
        self.me = me.or(self.me);
        ON.store(self.on, Ordering::Relaxed);
        if self.on {
            self.hook();
            if self.wide {
                self.hook_wide();
            }
        }
        let calls: Vec<Call> = match QUEUE.try_lock() {
            Ok(mut q) => q.drain(..).collect(),
            Err(_) => Vec::new(),
        };
        let now = Instant::now();
        if self.second.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1)) {
            let missed = DROPPED.swap(0, Ordering::Relaxed);
            if self.unlogged > 0 || missed > 0 {
                dlog!(Info, "sound", "{} more calls not logged in that second, {} not kept", self.unlogged, missed);
            }
            self.new_second();
            self.second = Some(now);
            self.lines = 0;
            self.unlogged = 0;
        }
        for c in calls {
            self.seen += 1;
            if self.lines < LINES_A_SECOND {
                self.lines += 1;
                dlog!(Info, "sound", "script: {}", line(&c));
            } else {
                self.unlogged += 1;
            }
            *self.counts.entry(c.id).or_default() += 1;
            if self.timed.len() == KEEP_TIMED {
                self.timed.pop_front();
            }
            self.timed.push_back((now, c));
            if self.kept.back() != Some(&c) {
                if self.kept.len() == KEEP {
                    self.kept.pop_front();
                }
                self.kept.push_back(c);
            }
        }
        if let Some(n) = self.replay.take() {
            self.do_replay(m, n);
        }
        if let Some(n) = self.moment.take() {
            match self.nth_moment(n) {
                Some(_) if self.job.is_some() => m.notify("co-op: still asking the last moment again", 3000),
                Some(moment) => {
                    dlog!(Warn, "sound", "replay: moment {n} ({}), over {:.1} s", moment.label(), moment.calls.last().map_or(0.0, |(t, _)| t.as_secs_f32()));
                    self.job = Some(Job { began: Instant::now(), moment, next: 0 });
                }
                None => m.notify("co-op: no such moment kept (sound moments)", 4000),
            }
        }
        self.drive_job(m);
    }

    /// An unnamed native a script asks again and again.
    fn chatty(&self, id: u64) -> bool {
        natives::name_of(id).is_none() && self.counts.get(&id).is_some_and(|n| *n > CHATTY)
    }

    /// The moments kept, oldest first.
    fn moments(&self) -> Vec<Moment> {
        let calls: Vec<(Instant, Call)> = self.timed.iter().filter(|(_, c)| !self.chatty(c.id)).copied().collect();
        let Some(first) = calls.first().map(|(t, _)| *t) else { return Vec::new() };
        let times: Vec<f64> = calls.iter().map(|(t, _)| t.saturating_duration_since(first).as_secs_f64()).collect();
        moments_of(&times, GAP.as_secs_f64())
            .into_iter()
            .map(|r| {
                let at = calls[r.start].0;
                let mut kept: Vec<(Duration, Call)> = Vec::new();
                for (t, c) in &calls[r] {
                    // The same call again says nothing new: its result is
                    // left out of the comparison (a question's answer changes).
                    let same = |k: &Call| k.id == c.id && k.argc == c.argc && k.args == c.args && k.blobs == c.blobs;
                    if !kept.iter().any(|(_, k)| same(k)) {
                        kept.push((t.saturating_duration_since(at), *c));
                    }
                }
                Moment { at, calls: kept }
            })
            .collect()
    }

    /// The `n`th newest moment.
    fn nth_moment(&self, n: usize) -> Option<Moment> {
        let mut all = self.moments();
        (n >= 1 && n <= all.len()).then(|| all.swap_remove(all.len() - n))
    }

    /// Why a call can't be made again now, if it can't: a character or
    /// car it names is gone (a call about a deleted one crashed the game),
    /// or it hands over more blocks than were kept.
    fn unsafe_now(&self, m: &Mod, c: &Call) -> Option<&'static str> {
        // Every entity's guid has the same first cell in one game: a `v`
        // argument that begins with the player's is an entity, not a place.
        let ours = self.me?.low;
        for cell in pair_cells(c.id).filter(|cell| cell + 1 < c.argc && c.args[*cell] == ours) {
            if !crate::world::exists(m, Guid { low: c.args[cell], high: c.args[cell + 1] }) {
                return Some("who it is about is gone");
            }
        }
        let kept = |cell: usize| c.blobs.iter().flatten().any(|(k, _)| *k == cell);
        pointer_cells(c.id).any(|cell| cell < c.argc && could_be_a_block(c.args[cell]) && !kept(cell)).then_some("it hands over more blocks than were kept")
    }

    /// Makes one call again. Each block the script handed over is long
    /// gone (it was on the script's stack): a copy of ours stands in, so
    /// what the native reads is what it read then, and what it writes
    /// lands in our memory, not the script's.
    fn ask_again(&mut self, m: &Mod, c: &Call) -> Option<u64> {
        if let Some(why) = self.unsafe_now(m, c) {
            dlog!(Info, "sound", "replay: {} left out: {why}", name_of(c.id));
            return None;
        }
        let mut blobs = c.blobs;
        let mut args = Args::new();
        for (i, a) in c.args[..c.argc].iter().enumerate() {
            args = match blobs.iter_mut().flatten().find(|(cell, _)| *cell == i) {
                Some((_, block)) => args.ptr(block.as_mut_ptr()),
                None => args.u64(*a),
            };
        }
        dlog!(Warn, "sound", "replay: calling {} again (a crash here is the answer)", line(c));
        crate::debug::flush();
        let r = m.call(c.id, &args).map(|r| r.0[0]);
        self.replayed += 1;
        match r {
            Some(r) => dlog!(Info, "sound", "replay: {} gave {r:x}", name_of(c.id)),
            None => dlog!(Info, "sound", "replay: {} could not be called", name_of(c.id)),
        }
        r
    }

    /// Makes the calls of the moment being asked again that are due.
    fn drive_job(&mut self, m: &Mod) {
        let Some(mut job) = self.job.take() else { return };
        let since = job.began.elapsed();
        while let Some((after, c)) = job.moment.calls.get(job.next).copied() {
            if after > since {
                break;
            }
            self.ask_again(m, &c);
            job.next += 1;
        }
        if job.next < job.moment.calls.len() {
            self.job = Some(job);
        } else {
            dlog!(Info, "sound", "replay: the moment's {} calls were made", job.moment.calls.len());
            m.notify(&format!("co-op: asked again, {} calls", job.moment.calls.len()), 4000);
        }
    }

    fn nth(&self, n: usize) -> Option<Call> {
        self.kept.len().checked_sub(n).and_then(|i| self.kept.get(i)).copied()
    }

    fn do_replay(&mut self, m: &Mod, n: usize) {
        let Some(c) = self.nth(n) else {
            m.notify("co-op: no such sound call kept (sound list)", 4000);
            return;
        };
        let said = match self.ask_again(m, &c) {
            Some(r) => format!("{} asked again: gave {r:x}", name_of(c.id)),
            None => format!("{} was not called (see the log)", name_of(c.id)),
        };
        m.notify(&format!("co-op: {said}"), 5000);
    }

    fn status(&self) -> String {
        format!(
            "sound watch {}: {} natives watched, wide sweep {} ({} more, {} muted), {} calls seen, {} kept, {} replayed",
            if self.on { "on" } else { "off" },
            self.watching,
            if self.wide { "on" } else { "off" },
            self.wide_watching,
            self.muted,
            self.seen,
            self.kept.len(),
            self.replayed
        )
    }
}

impl Feature for SoundWatch {
    fn name(&self) -> &'static str {
        "sound"
    }

    fn step(&mut self, m: &Mod, f: &Frame) -> Option<(String, bool)> {
        self.run(m, f.me);
        None
    }

    fn idle(&mut self, m: &Mod, me: Option<Guid>) {
        self.run(m, me);
    }

    fn menu(&mut self, ui: &mut Ui, _connected: bool) {
        ui.submenu("Sound relay (experimental)", |ui| {
            if ui.toggle("Log what scripts ask of the sound", &mut self.on) {
                dlog!(Info, "sound", "watch {}", if self.on { "on" } else { "off" });
            }
            if ui.toggle("Wide sweep: unnamed sound natives too", &mut self.wide) {
                dlog!(Info, "sound", "wide sweep {}", if self.wide { "on" } else { "off" });
            }
            ui.info("Seen", format!("{} calls, {} natives watched, {} muted", self.seen, self.watching + self.wide_watching, self.muted));
            // The newest moments, each with a button to ask it again.
            let now = Instant::now();
            let offered: Vec<(usize, String, String)> = self
                .moments()
                .iter()
                .rev()
                .take(OFFERED)
                .enumerate()
                .map(|(i, mo)| (i + 1, format!("Ask again (may crash): {} s ago", now.saturating_duration_since(mo.at).as_secs()), mo.label()))
                .collect();
            for (n, label, what) in offered {
                if ui.button_with(&label, what) {
                    self.moment = Some(n);
                }
            }
        });
    }

    fn command(&mut self, words: &[&str]) -> Option<Result<String, String>> {
        let ["sound", rest @ ..] = words else {
            return None;
        };
        Some(parse(rest).map(|ask| match ask {
            Ask::Status => self.status(),
            Ask::Watch(on) => {
                self.on = on;
                format!("sound watch {}{}", if on { "on" } else { "off" }, if on { ": what the scripts ask of the sound goes to the log" } else { "" })
            }
            Ask::Wide(on) => {
                self.wide = on;
                format!("sound wide sweep {} (it takes effect with sound watch on; once hooked it stays for this game)", if on { "on" } else { "off" })
            }
            Ask::Moments => {
                let now = Instant::now();
                let all = self.moments();
                if all.is_empty() {
                    return "no moments kept yet (sound watch on, then play)".to_owned();
                }
                let mut s = String::new();
                for (i, mo) in all.iter().rev().take(OFFERED).enumerate() {
                    s.push_str(&format!("{}: {} s ago, {}\n", i + 1, now.saturating_duration_since(mo.at).as_secs(), mo.label()));
                }
                s
            }
            Ask::Moment(n) => {
                self.moment = Some(n);
                format!("queued: moment {n} asked again (it can crash the game)")
            }
            Ask::List => {
                if self.kept.is_empty() {
                    return "no sound calls kept yet (sound watch on, then play)".to_owned();
                }
                let mut s = String::new();
                for (i, c) in self.kept.iter().rev().take(8).enumerate() {
                    s.push_str(&format!("{}: {}\n", i + 1, line(c)));
                }
                s
            }
            Ask::Replay(n) => {
                self.replay = Some(n);
                format!("queued: replay of sound call {n} (runs on the next frame; it can crash the game)")
            }
        }))
    }

    fn describe(&self) -> String {
        self.status()
    }

    fn experimental(&self) -> bool {
        true
    }

    fn kept(&self) -> Vec<(&'static str, String)> {
        let word = |on: bool| if on { "on" } else { "off" }.to_owned();
        vec![("sound_watch", word(self.on)), ("sound_wide", word(self.wide))]
    }

    fn restore(&mut self, key: &str, value: &str) {
        match key {
            "sound_watch" => self.on = value == "on",
            "sound_wide" => self.wide = value == "on",
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_are_left_out_and_doings_are_watched() {
        assert!(!does_something("IS_SCRIPTED_CONVERSATION_PLAYING"));
        assert!(!does_something("_IS_ANY_CONVERSATION_PLAYING"));
        assert!(!does_something("GET_MUSIC_PLAYTIME"));
        assert!(!does_something("AUDIO_IS_MUSIC_PLAYING"));
        assert!(does_something("_TRIGGER_MUSIC_EVENT_WITH_HASH"));
        assert!(does_something("PLAY_PED_AMBIENT_SPEECH_NATIVE"));
        let names: Vec<_> = wanted().map(|(n, _)| n).collect();
        assert!(names.contains(&"CREATE_NEW_SCRIPTED_CONVERSATION"));
        assert!(!names.contains(&"IS_AMBIENT_SPEECH_PLAYING"));
        // Every block native is one of those watched.
        assert_eq!(pointer_cells(natives::PLAY_PED_AMBIENT_SPEECH_NATIVE).collect::<Vec<_>>(), vec![2]);
        assert_eq!(pair_cells(natives::PLAY_PED_AMBIENT_SPEECH_NATIVE).collect::<Vec<_>>(), vec![0]);
        assert_eq!(cells("v i i q v f").collect::<Vec<_>>(), vec![(0, "v"), (2, "i"), (3, "i"), (4, "q"), (5, "v"), (7, "f")]);
    }

    #[test]
    fn a_call_is_copied_with_its_block() {
        ON.store(true, Ordering::Relaxed);
        let block: [u64; BLOB_WORDS] = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        let args = [0xaaaa, 0xbbbb, block.as_ptr() as u64];
        let ret = 1u64;
        on_call(natives::PLAY_PED_AMBIENT_SPEECH_NATIVE, args.as_ptr(), 3, &raw const ret);
        let got = QUEUE.lock().unwrap().pop_back().unwrap();
        assert_eq!(got.argc, 3);
        assert_eq!(got.args[..3], args);
        assert_eq!(got.ret, Some(1));
        assert_eq!(got.blobs, [Some((2, block)), None]);
        let text = line(&got);
        assert!(text.starts_with("PLAY_PED_AMBIENT_SPEECH_NATIVE (aaaa bbbb "), "{text}");
        assert!(text.ends_with("block 11 22 33 44 55 66 77 88"), "{text}");
    }

    #[test]
    fn only_likely_addresses_are_read() {
        assert!(!could_be_a_block(0));
        assert!(!could_be_a_block(0x1234));
        assert!(!could_be_a_block(0x7ff6_1234_5671));
        assert!(!could_be_a_block(0xffff_8000_0000_0000));
        assert!(could_be_a_block(0x0000_01f4_2a3b_4c50));
    }

    #[test]
    fn the_wide_sweep_takes_the_unnamed_ones_between_the_sound_natives() {
        let wide = unnamed_among_the_sound();
        assert!(wide.len() > 100 && wide.len() < 480, "{}", wide.len());
        assert!(wide.iter().all(|id| natives::name_of(*id).is_none()));
        // With the named ones and the phone's, they fit the host's watcher.
        assert!(wide.len() + wanted().count() + 8 <= 512);
        let named = name_of(natives::PLAY_PAIN);
        assert_eq!(named, "PLAY_PAIN");
        assert!(name_of(wide[0]).contains('@'), "{}", name_of(wide[0]));
    }

    #[test]
    fn a_noisy_unnamed_native_is_muted() {
        ON.store(true, Ordering::Relaxed);
        let id = unnamed_among_the_sound()[0];
        let b = bucket(id);
        COUNTS[b].store(0, Ordering::Relaxed);
        MUTED[b].store(false, Ordering::Relaxed);
        for _ in 0..NOISY + 5 {
            on_call(id, std::ptr::null(), 0, std::ptr::null());
        }
        assert!(MUTED[b].load(Ordering::Relaxed));
        MUTED[b].store(false, Ordering::Relaxed);
        COUNTS[b].store(0, Ordering::Relaxed);
    }

    #[test]
    fn commands_are_parsed() {
        assert_eq!(parse(&["wide", "on"]), Ok(Ask::Wide(true)));
        assert_eq!(parse(&["moment", "2"]), Ok(Ask::Moment(2)));
        assert_eq!(parse(&["moments"]), Ok(Ask::Moments));
        assert_eq!(parse(&[]), Ok(Ask::Status));
        assert_eq!(parse(&["watch", "on"]), Ok(Ask::Watch(true)));
        assert_eq!(parse(&["replay"]), Ok(Ask::Replay(1)));
        assert_eq!(parse(&["replay", "3"]), Ok(Ask::Replay(3)));
        assert!(parse(&["replay", "0"]).is_err());
        assert!(parse(&["loud"]).is_err());
    }

    #[test]
    fn quiet_ends_a_moment() {
        assert_eq!(moments_of(&[], 2.5), Vec::<std::ops::Range<usize>>::new());
        assert_eq!(moments_of(&[0.0], 2.5), vec![0..1]);
        assert_eq!(moments_of(&[0.0, 0.7, 1.7, 9.0, 9.1, 20.0], 2.5), vec![0..3, 3..5, 5..6]);
    }

    #[test]
    fn a_moment_leaves_out_questions_and_repeats() {
        let call = |id, arg| Call { id, argc: 1, args: [arg, 0, 0, 0, 0, 0, 0, 0, 0, 0], ret: None, blobs: [None; MAX_BLOBS] };
        let unnamed = unnamed_among_the_sound();
        let (doing, question) = (unnamed[0], unnamed[1]);
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let mut s = SoundWatch::default();
        s.counts.insert(question, CHATTY + 1);
        s.timed.extend([
            (at(0), call(natives::ADD_PED_TO_CONVERSATION, 7)),
            (at(10), call(question, 7)),
            (at(900), call(doing, 7)),
            (at(950), Call { ret: Some(1), ..call(doing, 7) }),
            (at(9000), call(natives::STOP_SCRIPTED_CONVERSATION, 7)),
        ]);
        let all = s.moments();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].calls.iter().map(|(t, c)| (t.as_millis(), c.id)).collect::<Vec<_>>(), vec![(0, natives::ADD_PED_TO_CONVERSATION), (900, doing)]);
        assert_eq!(all[0].label(), "2 calls: add ped to conversation");
        assert_eq!(s.nth_moment(1).map(|m| m.calls.len()), Some(1));
        assert!(s.nth_moment(3).is_none() && s.nth_moment(0).is_none());
    }

    #[test]
    fn replay_counts_from_the_newest() {
        let call = |id| Call { id, argc: 0, args: [0; MAX_SLOTS], ret: None, blobs: [None; MAX_BLOBS] };
        let mut s = SoundWatch::default();
        s.kept.extend([call(1), call(2), call(3)]);
        assert_eq!(s.nth(1).map(|c| c.id), Some(3));
        assert_eq!(s.nth(3).map(|c| c.id), Some(1));
        assert_eq!(s.nth(4), None);
        assert_eq!(s.nth(0), None);
    }
}
