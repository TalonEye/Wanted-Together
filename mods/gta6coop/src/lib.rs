//! gta6coop: story co-op for Larp. One player hosts, the other joins; each
//! plays their own story save, one as Jason and one as Lucia, and sees the
//! other in their world. The guest follows the host's time and weather.
//!
//! Console (F9): `mod coop host`, `mod coop join <address>`, `mod coop
//! leave`, `mod coop role jason|lucia|auto`, `mod coop tp`, `mod coop`
//! for the status. F7 opens the same as a menu.
//!
//! On VODKA there is no console and no mod table: the mod finds the game's
//! natives itself (`host/mod.rs`), needs no other mod, and the menu (F1
//! there) does all of it, with fields to type the address, name and code
//! into.
//!
//! For testing: every game session writes a detailed log (`mod coop log`),
//! F8 (or `mod coop mark <note>`) marks a moment in both players' logs, and
//! `mod coop dump` writes everything the mod knows into it.

mod asked;
mod autotest;
mod phoneprobe;
mod cmdfile;
mod commands;
mod companion;
mod crowd;
mod debug;
mod doors;
mod down;
mod feature;
mod fieldtest;
mod follow;
mod hud;
mod partner;
mod logshare;
mod menu;
mod mission_sync;
mod missions;
mod moves;
mod objects;
mod orders;
mod gamepad;
mod ownpart;
mod phone;
mod probe;
mod raster;
mod report;
mod savesync;
mod script_names;
mod selftest;
mod settings;
mod share;
mod signals;
mod puppet;
mod soundwatch;
mod samelead;
mod leadped;
mod scenewait;
mod scenewatch;
mod spectate;
mod steps;
mod story;
mod summary;
mod sync;
mod team;
mod together;
mod host;
mod weather_names;
mod wheel;
mod world;

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use coop_net::{Drive, Event, NetStats, PlayerState, Role, Rules, Session, Status, Timing, View, flags};
use larp_mod_api::menu::Menu;
use larp_mod_api::{Mod, Tone, game, larp_mod};

use debug::dlog;
#[allow(unused_imports)]
use feature::Feature;
use partner::Partner;
use sync::WorldSync;

use commands::{Action, parse_command, run};
use menu::{Edit, Field, Typing, build_menu, done_is_private, edit, show_typing, status_short};
use report::{Perf, Seen, describe_me, drain_trace, dump, header, mark, note_changes, snapshot, stats_line};
use settings::{Settings, describe_rules, key_name};

larp_mod!("gta6coop", main);

/// How often this player's state goes out (about 20 a second).
const SEND_EVERY: Duration = Duration::from_millis(50);
/// How often the role is worked out again from the player's model.
const ROLE_EVERY: Duration = Duration::from_secs(1);
/// How often both players' positions go in the log (at debug).
const SNAPSHOT_EVERY: Duration = Duration::from_secs(1);
/// How often the link's and the frame's numbers go in the log (at debug).
const STATS_EVERY: Duration = Duration::from_secs(5);
/// How often the clock offset goes in the log (always), for merging logs.
const OFFSET_EVERY: Duration = Duration::from_secs(10);
/// Silence from the partner worth a line, well before the link gives up.
const QUIET_AFTER: Duration = Duration::from_secs(2);

/// Who reads the link, and how long the partner may be silent.
///
/// On VODKA the game reads it once a frame, as it always has there. The game
/// stops our frames on loading screens (a story load can take over a
/// minute), so the partner is given two minutes before the link gives up.
fn link() -> (Drive, Timing) {
    if host::active() {
        (Drive::Polled, Timing { peer_timeout: Duration::from_secs(120), give_up: Duration::from_secs(120), ..Timing::default() })
    } else {
        (Drive::Thread, Timing::default())
    }
}

/// How long the partner's stand-in waits, frozen, after the link drops,
/// for them to come back (the guest's link keeps trying this long too).
const HOLD_FOR: Duration = Duration::from_secs(120);

/// The rules in play: the host's own, or what the host sent.
fn rules_now(c: &Coop, view: &View) -> Rules {
    if view.hosting || c.session.is_none() {
        c.settings.rules()
    } else {
        view.partner.as_ref().and_then(|p| p.world.as_ref()).map(|w| w.rules).unwrap_or_default()
    }
}

struct Coop {
    settings: Settings,
    session: Option<Session>,
    session_started: Option<Instant>,
    partner: Partner,
    world: WorldSync,
    latch: sync::Latch,
    team: team::Team,
    hud: hud::Hud,
    /// The rules last seen in play, to log when they change.
    rules_seen: Option<Rules>,
    selftest: Option<selftest::SelfTest>,
    /// Getting together, spectating, story, signals, gifts, driver swap.
    features: feature::Features,
    /// The experimental switches as last kept (`extras.txt`).
    kept: Vec<(&'static str, String)>,
    last_send: Option<Instant>,
    last_role_check: Option<Instant>,
    /// The role this game plays now (chosen, or from its model).
    role: Option<Role>,
    /// The same-role warning has been shown for this pairing.
    warned_same_role: bool,
    /// The last command typed into the menu, offered again next time.
    last_command: String,
    // What the log needs.
    natives_checked: bool,
    marks: u32,
    perf: Perf,
    last_snapshot: Option<Instant>,
    last_stats: Option<Instant>,
    last_offset: Option<Instant>,
    stats_before: NetStats,
    /// This player's latest sample.
    me_state: Option<PlayerState>,
    me_seen: Option<Seen>,
    them_seen: Option<Seen>,
    had_player: Option<bool>,
    local_scene: bool,
    /// The partner has been quiet since then.
    quiet_since: Option<Instant>,
    /// The partner's name, as last heard (for the summary).
    partner_name: String,
    /// The log's error and warning counts when the session started.
    counts_at_start: [u64; 5],
    /// When the link dropped with the stand-in kept waiting (see `HOLD_FOR`).
    held_since: Option<Instant>,
    field: fieldtest::FieldTest,
    /// The field test pressed the interact key: counts next frame.
    press_interact: bool,
    /// Last look for a police car to save for the field test.
    police_look: Option<Instant>,
    /// The menu as an app on the game's phone.
    phone: phone::Phone,
    /// The menu's controller, as the game reads it.
    gamepad: gamepad::GamePad,
    /// The unattended test (`tools/test.ps1 -Auto`), its events this frame,
    /// and what it asked for.
    auto: autotest::AutoTest,
    auto_events: Vec<Event>,
    auto_wants: Vec<autotest::Want>,
}

static COOP: Mutex<Option<Coop>> = Mutex::new(None);

fn coop() -> MutexGuard<'static, Option<Coop>> {
    COOP.lock().unwrap_or_else(PoisonError::into_inner)
}

fn main(m: Mod) {
    if !host::may_start() {
        return;
    }
    let settings = Settings::load(&m);
    let path = debug::open(&m, settings.log_level);
    debug::install_panic_hook();
    let c = Coop {
        settings,
        session: None,
        session_started: None,
        partner: Partner::default(),
        world: WorldSync::default(),
        latch: sync::Latch::default(),
        team: team::Team::default(),
        hud: hud::Hud::default(),
        rules_seen: None,
        selftest: None,
        features: feature::Features::default(),
        kept: Vec::new(),
        last_send: None,
        last_role_check: None,
        role: None,
        warned_same_role: false,
        last_command: String::new(),
        natives_checked: false,
        marks: 0,
        perf: Perf::default(),
        last_snapshot: None,
        last_stats: None,
        last_offset: None,
        stats_before: NetStats::default(),
        me_state: None,
        me_seen: None,
        them_seen: None,
        had_player: None,
        local_scene: false,
        quiet_since: None,
        partner_name: String::new(),
        counts_at_start: [0; 5],
        held_since: None,
        field: fieldtest::FieldTest::default(),
        press_interact: false,
        police_look: None,
        phone: phone::Phone::default(),
        gamepad: gamepad::GamePad::default(),
        auto: autotest::AutoTest::default(),
        auto_events: Vec::new(),
        auto_wants: Vec::new(),
    };
    let mut c = c;
    c.kept = feature::load_kept(&m, &mut c.features);
    header(&m, &c);
    c.auto = autotest::AutoTest::load(&m);
    c.phone.set_auto(phoneprobe::PhoneProbe::load(&m));
    dlog!(Info, "mod", "experimental switches (off unless kept on): {:?}", c.kept);
    let menu_key = c.settings.menu_key;
    *coop() = Some(c);
    m.log(&format!(
        "Wanted Together loaded: {} for the menu{}. Log: {}",
        key_name(menu_key),
        if host::active() { "" } else { ", or `mod coop` in the console" },
        path.map_or_else(|| "(none: see above)".into(), |p| p.display().to_string())
    ));

    let t = m.clone();
    let mut menu = Menu::new("Wanted Together").key(menu_key).width(46);
    let mut typing = None;
    m.on_tick(move || tick(&t, &mut menu, &mut typing));

    let c = m.clone();
    m.on_command("coop", move |args| {
        let reply = match parse_command(args) {
            Ok(action) => run(&c, action),
            Err(usage) => Err(usage),
        };
        match &reply {
            Ok(text) => dlog!(Info, "command", "`mod coop {}` -> {}", args.trim(), text.lines().next().unwrap_or("")),
            Err(text) => dlog!(Info, "command", "`mod coop {}` refused: {text}", args.trim()),
        }
        match reply {
            Ok(text) => text.lines().for_each(|l| c.reply(l)),
            Err(text) => c.reply(&format!("coop: {text}")),
        }
    });

    let u = m.clone();
    m.on_unload(move || {
        dlog!(Info, "mod", "unloading (the game is closing, or a new build was copied in)");
        if let Some(mut c) = coop().take() {
            end_session(&u, &mut c, "the mod unloaded");
        }
        debug::close("the mod unloaded");
        debug::remove_panic_hook();
    });
}

/// This build: the package version and when it was built, sent in the
/// handshake so two different builds are named when they meet.
fn version() -> String {
    format!("{}+{}", env!("CARGO_PKG_VERSION"), env!("COOP_BUILD_UNIX"))
}

fn start_session(c: &mut Coop, s: Session) {
    c.session = Some(s);
    c.counts_at_start = debug::counts();
    c.session_started = Some(Instant::now());
    c.stats_before = NetStats::default();
    c.last_stats = Some(Instant::now());
    c.last_offset = None;
    c.them_seen = None;
    c.quiet_since = None;
}

fn end_session(m: &Mod, c: &mut Coop, why: &str) {
    asked::clear();
    if let Some(mut s) = c.session.take() {
        drain_trace(&s);
        dlog!(Info, "net", "session over ({why}) after {:.0} s; totals: {}", c.session_started.map_or(0.0, |t| t.elapsed().as_secs_f32()), stats_line(&s.stats(), s.send_errors()));
        dlog!(Info, "partner", "stand-in totals: {:?}", c.partner.counts);
        dlog!(Info, "team", "team totals: {:?}", c.team.counts);
        let counts = debug::counts();
        let input = summary::Input {
            secs: c.session_started.map_or(0.0, |t| t.elapsed().as_secs_f32()),
            me: &c.settings.name,
            partner: &c.partner_name,
            hosting: s.hosting(),
            net: &s.stats(),
            send_errors: s.send_errors(),
            team: &c.team.counts,
            stand_in: &c.partner.counts,
            features: c.features.all_ref().iter().map(|f| (f.name(), f.describe())).collect(),
            marks: c.marks,
            warnings: counts[1].saturating_sub(c.counts_at_start[1]),
            errors: counts[0].saturating_sub(c.counts_at_start[0]),
        };
        for line in summary::report(&input) {
            dlog!(Info, "summary", "{line}");
        }
        s.close();
        drain_trace(&s);
    }
    c.session_started = None;
    c.held_since = None;
    let me = game::player_ped(m);
    c.partner.remove(m, me);
    c.team.reset(m, me);
    for f in c.features.all() {
        f.reset(m, me);
    }
    c.hud.clear(m);
    c.world.release(m);
    c.warned_same_role = false;
    c.rules_seen = None;
}

/// What a row selected on the phone's Co-op screen does. Host while already
/// hosting only says so: the same press can also reach the mod's own menu.
fn phone_choice(choice: phone::CoopChoice, hosting: bool) -> Result<Action, String> {
    match choice {
        phone::CoopChoice::Host if !hosting => Ok(Action::Host { port: None, code: None }),
        phone::CoopChoice::Host | phone::CoopChoice::Players | phone::CoopChoice::Invite => Ok(Action::Status),
        phone::CoopChoice::Join => Err("Joining from the phone needs your partner's address, which the phone can't type yet: join from the Co-op menu".into()),
    }
}

fn tick(m: &Mod, menu: &mut Menu, typing: &mut Option<Typing>) {
    let mut actions = Vec::new();
    // Run after the lock on COOP is let go: [`run`] takes it itself, and
    // taking it twice froze the game for good (2026-12-23).
    let mut choices = Vec::new();
    let hosting;
    {
        let mut guard = coop();
        let Some(c) = guard.as_mut() else { return };
        c.perf.tick();
        let started = Instant::now();
        if let Some(s) = &c.session {
            s.poll();
        }
        frame(m, c);
        auto_frame(m, c);
        c.auto_wants.extend(cmdfile::take().into_iter().map(autotest::Want::Command));
        for want in std::mem::take(&mut c.auto_wants) {
            match want {
                autotest::Want::Host => actions.push(Action::Host { port: None, code: None }),
                autotest::Want::Join(address) => actions.push(Action::Join { address, code: None }),
                autotest::Want::Leave => actions.push(Action::Leave),
                autotest::Want::Press => c.press_interact = true,
                autotest::Want::Command(words) => {
                    let w: Vec<&str> = words.iter().map(String::as_str).collect();
                    // A feature's own command, or one of the mod's (`sync air on`).
                    let r = c.features.all().into_iter().find_map(|f| f.command(&w)).unwrap_or_else(|| {
                        commands::parse_command(&words.join(" ")).map(|a| {
                            actions.push(a);
                            "queued".into()
                        })
                    });
                    dlog!(Info, "autotest", "ran `{}`: {r:?}", words.join(" "));
                }
            }
        }
        c.perf.work(started.elapsed().as_secs_f32() * 1000.0);
        if typing.is_none() && m.key_pressed(c.settings.mark_key) {
            actions.push(Action::Mark(String::new()));
        }
        match typing {
            Some(t) => {
                let done = match edit(t, &m.typed()) {
                    Edit::Going => {
                        show_typing(m, t);
                        None
                    }
                    Edit::Done => Some(t.field.action(&t.text)),
                    Edit::Cancelled => Some(None),
                };
                if let Some(action) = done {
                    if action.is_none() {
                        dlog!(Info, "menu", "{:?} field cancelled (or left empty)", t.field);
                    } else {
                        dlog!(Info, "menu", "typed into {:?}: {}", t.field, if done_is_private(t.field) { "(hidden)".into() } else { format!("{:?}", t.text) });
                    }
                    if t.field == Field::Command && !t.text.trim().is_empty() {
                        c.last_command = t.text.trim().to_owned();
                    }
                    actions.extend(action);
                    *typing = None;
                    m.want_text(false);
                }
            }
            None => {
                let mut begin = None;
                menu.tick(m, |ui| build_menu(ui, c, &mut actions, &mut begin));
                if let Some(field) = begin {
                    let text = match field {
                        Field::Address => c.settings.last_join.clone().unwrap_or_default(),
                        Field::Name => c.settings.name.clone(),
                        Field::Code => c.settings.code.clone(),
                        Field::PunchFriend | Field::PunchHost => String::new(),
                        Field::Command => c.last_command.clone(),
                    };
                    dlog!(Info, "menu", "typing into {field:?}");
                    m.want_text(true);
                    let t = Typing { field, text };
                    show_typing(m, &t);
                    *typing = Some(t);
                }
            }
        }
        let status = status_short(c);
        let free = c.me_state.as_ref().is_some_and(|s| s.activity == coop_net::activity::FREE && !s.scene && !s.dead);
        c.gamepad.tick(m, menu.is_open());
        c.phone.tick(m, c.settings.phone_app, &status, free);
        choices.extend(c.phone.take_choices());
        hosting = c.session.as_ref().map(Session::view).is_some_and(|v| v.hosting && !matches!(v.status, Status::Closed(_)));
    }
    for choice in choices {
        let text = phone_choice(choice, hosting).and_then(|a| run(m, a)).unwrap_or_else(|e| e);
        dlog!(Info, "phone", "Co-op menu {choice:?} -> {}", text.lines().next().unwrap_or(""));
        m.notify(text.lines().next().unwrap_or(""), 8_000);
    }
    for action in actions {
        dlog!(Info, "menu", "{action:?}");
        // A typed command's whole answer also goes to a notice: the menu's
        // status line shows only its first line.
        let typed = matches!(action, Action::Typed(_));
        let result = match action {
            Action::Typed(words) => parse_command(&words).and_then(|a| run(m, a)),
            a => run(m, a),
        };
        let (text, tone) = match result {
            Ok(t) => (t, Tone::Good),
            Err(t) => (t, Tone::Warn),
        };
        if typed {
            dlog!(Info, "command", "typed in the menu -> {text}");
            let mut shown: String = text.lines().map(str::trim).collect::<Vec<_>>().join(" | ");
            if shown.chars().count() > 400 {
                shown = shown.chars().take(400).collect::<String>() + "...";
            }
            m.notify(&shown, 10_000);
        }
        dlog!(Info, "menu", "-> {}", text.lines().next().unwrap_or(""));
        menu.status(m, text.lines().next().unwrap_or("").to_owned(), tone);
    }
}

/// The unattended test's frame: what this game sees, for `autotest.rs`.
fn auto_frame(m: &Mod, c: &mut Coop) {
    if !c.auto.active() {
        c.auto_events.clear();
        return;
    }
    let view = c.session.as_ref().map(Session::view);
    let partner = view.as_ref().and_then(|v| v.partner.as_ref());
    let stand_in = c.partner.ped();
    let their_car = c.partner.car();
    let look = autotest::Look {
        me: c.me_state.as_ref(),
        protagonist: c.me_state.as_ref().and_then(|s| sync::role_of_model(s.model)).is_some(),
        connected: view.as_ref().is_some_and(|v| v.status == Status::Connected) && partner.is_some(),
        them: partner.and_then(|p| p.state.as_ref()),
        them_age: partner.and_then(|p| p.state_age),
        stand_in,
        stand_in_pos: stand_in.and_then(|g| world::coords(m, g)),
        their_car,
        their_car_pos: their_car.and_then(|g| world::coords(m, g)),
        counts: &c.partner.counts,
        booms_made: c.features.objects.booms_made(),
        fires_made: c.features.objects.fires_made(),
        world: c.auto.is_guest().then(|| {
            let (rain, wind) = sync::air_now(m);
            let mut w = autotest::World { rain, wind, blips: c.features.mission_sync.shown(), ..Default::default() };
            c.features.crowd.world_seen(m, &mut w);
            c.features.objects.world_seen(&mut w);
            c.features.doors.world_seen(&mut w);
            w
        }),
    };
    let events = std::mem::take(&mut c.auto_events);
    let wants = c.auto.step(m, &look, &events);
    c.auto_wants.extend(wants);
}

/// Every native this mod uses, by name and id.
fn natives_used(features: &feature::Features) -> Vec<(&'static str, u64)> {
    let mut all: Vec<(&'static str, u64)> = world::NATIVES.to_vec();
    all.extend_from_slice(sync::NATIVES);
    all.extend_from_slice(gamepad::NATIVES);
    all.extend_from_slice(moves::NATIVES);
    for f in features.all_ref() {
        all.extend_from_slice(f.natives());
    }
    all.sort_unstable();
    all.dedup();
    all
}

/// Every native this mod uses, looked up once in this game build. Takes
/// the mod's state from the caller: it runs inside a frame, which already
/// holds the lock (taking it again here would hang the game).
fn check_natives(m: &Mod, c: &Coop) {
    let all = natives_used(&c.features);
    let missing: Vec<&str> = all.iter().filter(|(_, hash)| !m.native_exists(*hash)).map(|(name, _)| *name).collect();
    if missing.is_empty() {
        dlog!(Info, "native", "all {} natives the mod uses are in this game build", all.len());
    } else {
        dlog!(Warn, "native", "{} of {} natives are missing in this game build: {}", missing.len(), all.len(), missing.join(", "));
    }
}

/// With no police car saved for the field test: the first car this player
/// drives with its siren on (only police cars have one) is saved as it.
/// Looked at once a second, and never once one is saved.
fn learn_police_car(m: &Mod, c: &mut Coop, me: larp_mod_api::Guid) {
    if c.settings.test_police != 0 || c.police_look.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
        return;
    }
    c.police_look = Some(Instant::now());
    let Some(car) = world::vehicle_of(m, me) else { return };
    if world::seat_of(m, me, car) != Some(-1) || !world::siren_on(m, car) {
        return;
    }
    let Some(model) = world::model_of(m, car).filter(|v| *v != 0) else { return };
    c.settings.test_police = model;
    c.settings.save(m);
    dlog!(Info, "fieldtest", "you drive with a siren on: saved {model:016x} as the field test's police car");
    m.notify("co-op: saved this police car for the field test", 4000);
}

fn frame(m: &Mod, c: &mut Coop) {
    if !c.natives_checked {
        c.natives_checked = true;
        check_natives(m, c);
    }
    feature::save_kept(m, &c.features, &mut c.kept);
    let me = game::player_ped(m);
    if c.had_player != Some(me.is_some()) {
        c.had_player = Some(me.is_some());
        dlog!(Info, "state", "{}", if me.is_some() { "this game has a player in the world" } else { "no player in the world (loading?)" });
    }
    let local_scene = world::watching_scene(m);
    c.local_scene = local_scene;

    // Which protagonist this game plays: read from its model, else chosen.
    if c.last_role_check.is_none_or(|t| t.elapsed() >= ROLE_EVERY) {
        c.last_role_check = Some(Instant::now());
        let from_model = me.and_then(|p| world::model_of(m, p)).and_then(sync::role_of_model);
        let role = from_model.or(c.settings.role);
        if role != c.role {
            dlog!(Info, "state", "playing {:?} now ({})", role, if from_model.is_some() { "from the player's model" } else { "chosen" });
            c.role = role;
            if let Some(s) = &c.session {
                s.set_role(role);
            }
        }
    }

    c.team.configure(c.settings.down_health, Duration::from_secs(u64::from(c.settings.bleed_out_secs)));
    if let Some(t) = &mut c.selftest
        && !t.step(m, me, c.settings.down_health)
    {
        c.selftest = None;
    }

    // This player's state, for sending and for the log. Shots and the aim
    // point are caught every frame.
    if let Some(p) = me {
        c.latch.frame(m, p);
        learn_police_car(m, c, p);
    }
    let mut sent_now = false;
    if c.last_send.is_none_or(|t| t.elapsed() >= SEND_EVERY) {
        c.last_send = Some(Instant::now());
        c.me_state = me.and_then(|p| sync::sample(m, p, &mut c.latch));
        if let Some(s) = c.me_state.as_mut()
            && c.team.downed()
        {
            s.flags |= flags::DOWNED;
        }
        if let Some(s) = c.me_state.as_mut() {
            s.story = c.features.companion.story_ped();
        }
        note_changes("me", &mut c.me_seen, c.me_state.as_ref().map(Seen::of));
        sent_now = true;
    }

    let Some(session) = &c.session else {
        c.hud.clear(m);
        for f in c.features.all() {
            f.idle(m, me);
        }
        // The companion let go in its idle: the stand-in may show again.
        c.partner.stand_aside = false;
        snapshot(m, c, None);
        return;
    };
    drain_trace(session);
    let rules = rules_now(c, &session.view());
    let partner_name = session.view().partner.map_or_else(|| "your partner".to_owned(), |p| p.name);
    if partner_name != "your partner" {
        c.partner_name.clone_from(&partner_name);
    }
    // Events for the features, handed over once the frame is known.
    let mut for_features = Vec::new();
    for event in session.events() {
        match event {
            Event::Joined { name, role } => {
                let text = format!("co-op: {name} is here{}", role.map_or(String::new(), |r| format!(" as {}", r.name())));
                dlog!(Info, "net", "{name} joined as {role:?}");
                m.notify(&text, 6000);
                m.log(&text);
                c.warned_same_role = false;
                c.last_offset = None;
                if c.held_since.take().is_some() {
                    dlog!(Info, "net", "{name} came back: their stand-in carries on");
                }
                let theirs = session.view().partner.map(|p| p.version).unwrap_or_default();
                if theirs != version() {
                    let them = if theirs.is_empty() { "an older build".to_owned() } else { theirs };
                    dlog!(Warn, "net", "{name} runs gta6coop {them}, you run {}: same protocol, but not the same build", version());
                    m.notify(&format!("co-op: {name} runs a different build ({them}; you {}). It may misbehave: use the same one.", version()), 10_000);
                }
            }
            Event::Left { name, reason } => {
                let text = format!("co-op: {name} {reason}");
                dlog!(Info, "net", "{name} left: {reason}");
                m.notify(&text, 6000);
                m.log(&text);
                if reason == "connection lost" {
                    // They may come back: keep their stand-in waiting.
                    c.partner.hold(m);
                    c.held_since = Some(Instant::now());
                    dlog!(Info, "net", "keeping {name}'s stand-in waiting for {} s", HOLD_FOR.as_secs());
                } else {
                    c.partner.remove(m, me);
                    c.held_since = None;
                }
                c.hud.clear(m);
                c.world.release(m);
                c.them_seen = None;
                for f in c.features.all() {
                    f.reset(m, me);
                }
            }
            Event::Hit { amount, weapon } => c.team.on_hit(m, me, rules, amount, weapon, &partner_name),
            Event::Revived => c.team.on_revived(m, me, &partner_name),
            Event::Payout { amount } => c.team.on_payout(m, me, rules, amount, &partner_name),
            Event::RoleChanged { name, role } => {
                dlog!(Info, "net", "{name} now plays {role:?}");
                m.notify(&format!("co-op: {name} now plays {}", role.map_or("someone else", Role::name)), 5000);
                c.warned_same_role = false;
            }
            Event::Mark { name, id, note } => {
                c.auto.on_mark(&note, &c.partner.counts, c.partner.ped());
                dlog!(Info, "mark", "MARK #{id} by {name} (received): {}", if note.is_empty() { "(no note)" } else { &note });
                m.notify(&format!("co-op: {name} marked a moment (#{id})"), 4000);
                let d = dump(m, c);
                dlog!(Info, "dump", "at mark #{id} by {name}:\n{d}");
                debug::flush();
            }
            e @ Event::Test(_) => for_features.push(e),
            e @ (Event::Asked { .. }
            | Event::Answered { .. }
            | Event::Signal(_)
            | Event::Gift(_)
            | Event::Impact { .. }
            | Event::SaveAsked
            | Event::SaveOffered(_)
            | Event::SaveWanted { .. }
            | Event::SaveDone { .. }
            | Event::MissionStarted { .. }
            | Event::MissionEnded { .. }
            | Event::Step { .. }
            | Event::LogReceived { .. }
            | Event::Boom(_)
            | Event::Collected { .. }
            | Event::BoomAsked(_)
            | Event::HazardAsked(_)) => {
                match &e {
                    Event::LogReceived { name, bytes, missing } => dlog!(Debug, "net", "for the features: a log {name} ({} bytes, {missing} parts missing)", bytes.len()),
                    _ => dlog!(Debug, "net", "for the features: {e:?}"),
                }
                for_features.push(e);
            }
            Event::Failed(why) => {
                dlog!(Warn, "net", "session failed: {why}");
                m.notify(&format!("co-op: {why}"), 8000);
                m.log(&format!("co-op: {why}"));
            }
        }
    }
    c.auto_events.clone_from(&for_features);
    let Some(session) = &c.session else { return };

    let view = session.view();
    if let Status::Closed(why) = &view.status {
        let why = why.clone();
        end_session(m, c, &why);
        return;
    }
    if view.status != Status::Connected {
        c.field.abandon(m);
        if let Some(since) = c.held_since
            && since.elapsed() >= HOLD_FOR
        {
            dlog!(Info, "net", "the partner did not come back in {} s: removing their stand-in", HOLD_FOR.as_secs());
            c.partner.remove(m, me);
            c.held_since = None;
        }
        c.hud.clear(m);
        if c.partner.held()
            && let Some(since) = c.held_since
        {
            let left = HOLD_FOR.saturating_sub(since.elapsed()).as_secs();
            let mut p = larp_mod_api::panel::Panel::new(30);
            p.text(format!(" Link lost: waiting for {} to come back ({left} s)", c.partner_name), Tone::Warn);
            m.show_panel(larp_mod_api::panel::Surface::Hud, &p);
        }
        for f in c.features.all() {
            f.idle(m, me);
        }
        // The companion let go in its idle: the stand-in may show again.
        c.partner.stand_aside = false;
        snapshot(m, c, None);
        return;
    }
    if c.rules_seen != Some(rules) {
        dlog!(Info, "rules", "in play ({}): {}", if view.hosting { "yours, as host" } else { "the host's" }, describe_rules(rules));
        if c.rules_seen.is_some() {
            m.notify(&format!("co-op rules: {}", describe_rules(rules)), 5000);
        }
        c.rules_seen = Some(rules);
    }

    if sent_now
        && let Some(state) = &c.me_state
        && let Some(seq) = session.send_state(state)
    {
        dlog!(Trace, "send", "state #{seq}: {}", describe_me(state));
    }

    let partner = view.partner.as_ref();

    // Quiet spells from the partner, long before the link gives up.
    if let Some(p) = partner {
        match c.quiet_since {
            None if p.heard_ago > QUIET_AFTER => {
                c.quiet_since = Some(Instant::now() - p.heard_ago);
                dlog!(Info, "net", "nothing from {} for {:.1} s", p.name, p.heard_ago.as_secs_f32());
            }
            Some(since) if p.heard_ago < Duration::from_millis(500) => {
                dlog!(Info, "net", "{} heard again after {:.1} s of silence", p.name, since.elapsed().as_secs_f32());
                c.quiet_since = None;
            }
            _ => {}
        }
        note_changes(&format!("partner {}", p.name), &mut c.them_seen, p.state.as_ref().map(Seen::of));
    }

    let partner_role = partner.and_then(|p| p.role);
    if !c.warned_same_role
        && let (Some(mine), Some(theirs)) = (c.role, partner_role)
        && mine == theirs
    {
        c.warned_same_role = true;
        dlog!(Warn, "state", "both players play {}", mine.name());
        m.notify(&format!("co-op: you both play {}. One of you should load a {} save.", mine.name(), mine.other().name()), 10_000);
    }

    if view.hosting {
        // The save and crowd the guest should follow: see savesync.rs and crowd/.
        let extras = sync::HostExtras {
            save: c.features.savesync.stamp(m),
            crowd: c.features.crowd.sharing(),
        };
        c.features.mission_sync.saw_save(extras.save);
        c.world.host_tick_with(m, session, rules, extras);
    } else if c.settings.world_sync {
        c.world.guest_tick(m, partner.and_then(|p| p.world.as_ref()), local_scene, c.settings.air_sync);
    }

    if let Some(p) = partner {
        c.partner.set_round_trip(session.stats().rtt_avg_ms);
        c.partner.stand_aside = c.features.companion.stand_aside();
        c.partner.leads = c.features.samelead.telling();
        c.partner.lead_acts = c.features.samelead.acts(m, c.partner.ped());
        c.partner.own_lead = c.features.samelead.body();
        c.partner.story_ped = c.features.companion.taken_ped();
        c.partner.step(m, me, p.state.as_ref(), p.state_age, p.role, local_scene, rules);
        for (amount, weapon) in c.partner.hits.drain(..) {
            let sent = session.send_hit(amount, weapon);
            dlog!(Debug, "team", "hit on {} for {amount} sent ({sent})", p.name);
        }
    }

    // Shared trouble, and what to show.
    let key = key_name(c.settings.interact_key);
    let them = partner.and_then(|p| p.state.as_ref());
    let ctx = team::Ctx {
        me,
        them,
        name: &partner_name,
        stand_in: c.partner.ped(),
        their_car: c.partner.car(),
        rules,
        interact: m.key_pressed(c.settings.interact_key) || std::mem::take(&mut c.press_interact),
        key: &key,
    };
    let mut prompt = c.team.step(m, session, &ctx);
    let companion = c.features.companion.taken_ped();
    // The crowd's mission entities, for their blips (mission_sync.rs).
    c.features.companion.enemies_shown = c.features.crowd.sharing();
    let same = !view.hosting && c.features.mission_sync.same_as_host();
    if same != c.features.crowd.same_mission {
        c.features.crowd.same_mission = same;
        missions::set_both(same);
        dlog!(Info, "mission", "{}", if same { "both games run this mission: the host's people of it are not copied here" } else { "the host's mission does not run here: its people are copied" });
    }
    c.features.samelead.host_mission = c.features.mission_sync.host_mission().filter(|_| !view.hosting);
    let mission_ents = c.features.crowd.mission_ents(view.hosting);
    c.features.mission_sync.feed(view.hosting, mission_ents);
    if let Some(p) = partner {
        let f = feature::Frame {
            me,
            me_state: c.me_state.as_ref(),
            session,
            partner: p,
            them,
            hosting: view.hosting,
            local_scene,
            stand_in: c.partner.ped(),
            their_car: c.partner.car(),
            companion,
            downed: c.team.downed(),
            rules,
            joins: c.features.samelead.joins(view.hosting),
            // The team's revive or ride prompt, when shown, has the key.
            interact: ctx.interact && prompt.is_none(),
            settings: &c.settings,
        };
        for feature in c.features.all() {
            for e in for_features.iter().filter(|e| !matches!(e, Event::Test(_))) {
                feature.on_event(m, &f, e);
            }
            // The most urgent line shows: the team's first, then each feature's.
            if let Some(line) = feature.step(m, &f)
                && prompt.as_ref().is_none_or(|p| line.1 && !p.1)
            {
                prompt = Some(line);
            }
        }
    }
    // The field test: its messages, the events its steps wait for, its frame.
    for e in &for_features {
        c.field.on_event(m, session, e);
    }
    let field_reqs = {
        let look = fieldtest::Look {
            me,
            them,
            them_age: partner.and_then(|p| p.state_age),
            stand_in: c.partner.ped(),
            their_car: c.partner.car(),
            downed: c.team.downed(),
            spectating: c.features.spectate.watching(),
            spectate_on: c.settings.spectate,
            revive_on: rules.revive,
        };
        c.field.step(m, session, &look)
    };
    for req in field_reqs {
        match req {
            fieldtest::Request::Press => c.press_interact = true,
            fieldtest::Request::ResetPlayer => {
                if let Some(p) = me {
                    c.features.spectate.reset(m, Some(p));
                    let text = c.team.reset_player(m, p);
                    dlog!(Info, "fieldtest", "reset: {text}");
                }
            }
            fieldtest::Request::Command(words) => {
                let w: Vec<&str> = words.iter().map(String::as_str).collect();
                let r = c.features.all().into_iter().find_map(|f| f.command(&w)).unwrap_or_else(|| Err("no feature knows it".into()));
                dlog!(Info, "fieldtest", "ran `{}`: {r:?}", words.join(" "));
            }
        }
    }
    // The self-test's and the field test's panels have the corner while they show.
    if c.selftest.is_none() && !c.field.showing() {
        let info = partner.map(|_| hud::Info { name: &partner_name, them, me: c.me_state.as_ref(), stand_in: c.partner.ped(), prompt });
        c.hud.step(m, c.settings.hud, info);
    }

    // The clock offset, always: tools/merge_logs.py lines the logs up by it.
    let stats = session.stats();
    if let Some(offset) = stats.clock_offset_ms
        && c.last_offset.is_none_or(|t| t.elapsed() >= OFFSET_EVERY)
    {
        c.last_offset = Some(Instant::now());
        dlog!(
            Info,
            "clock",
            "clock-offset offset_ms={offset} rtt_ms={:.1} session={:016x} (partner's clock minus this PC's)",
            stats.clock_offset_rtt_ms.unwrap_or(0.0),
            stats.session_id.unwrap_or(0)
        );
    }
    for note in std::mem::take(&mut c.features.companion.marks) {
        mark(m, c, &note);
    }
    snapshot(m, c, partner);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_larp_the_link_has_its_own_thread() {
        assert_eq!(link().0, Drive::Thread);
    }

    #[test]
    fn a_row_on_the_phone_hosts_once() {
        use phone::CoopChoice;
        assert_eq!(phone_choice(CoopChoice::Host, false), Ok(Action::Host { port: None, code: None }));
        assert_eq!(phone_choice(CoopChoice::Host, true), Ok(Action::Status), "already hosting: not started over");
        assert_eq!(phone_choice(CoopChoice::Players, false), Ok(Action::Status));
        assert!(phone_choice(CoopChoice::Join, false).is_err());
    }
}
