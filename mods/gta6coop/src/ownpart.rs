//! The guest's own character as the partner in their copy of a mission.
//!
//! With `samelead.rs` the mission's script casts the guest's character as
//! the partner, and so gives the guest's own ped the partner's orders: walk
//! here, wait there, come along. Those would take the controls away. Here
//! the guest keeps them:
//!
//! - a walk is theirs to do. The script hears that the ped is at it, and the
//!   ped is given the order again once they are there, so that the rest of a
//!   sequence (and the script) goes on;
//! - going to or staying with somebody, or fighting, is theirs as well;
//! - a pose or anything else holds until they move;
//! - a scene (`TASK_ENTER_ANIM_SCENE`) is left alone.
//!
//! Only orders the mission's own script thread gives count: everything else
//! a player's ped is told to do is the game's business.

use std::time::{Duration, Instant};

use larp_mod_api::natives as n;
use larp_mod_api::{Args, Guid, Mod};

use crate::debug::{self, dlog};
use crate::orders::{self, Given, Order};
use crate::{host, world};

/// `joaat` of `INPUT_MOVE_LR` and `INPUT_MOVE_UD`.
const MOVES: [u32; 2] = [0x4d8f_b4c1, 0xfda8_3190];
/// The stick this far over, for this long, is meant.
const MEANT: f32 = 0.35;
const MEANT_FOR: Duration = Duration::from_millis(200);

/// What becomes of an order the script gave the guest's ped.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fate {
    /// The scene has the ped.
    Scene,
    /// The guest does it.
    Theirs,
    /// The ped does it, until the guest moves.
    Pose,
}

fn fate(task: u64, company: bool, walk_ahead: bool) -> Fate {
    if task == n::TASK_ENTER_ANIM_SCENE {
        Fate::Scene
    } else if company || walk_ahead {
        Fate::Theirs
    } else {
        Fate::Pose
    }
}

#[derive(Debug, Default)]
pub struct OwnPart {
    watched: bool,
    steered: Option<Guid>,
    /// A walk of theirs, until they are there.
    walk: Option<Order>,
    /// The ped holds a pose, or does the end of an order.
    posing: bool,
    moving_since: Option<Instant>,
    /// Orders left to the guest, and poses they walked out of.
    pub kept: u32,
    pub broken: u32,
}

/// Whether the guest wants to move, by the game's own controls.
fn wants_to_move(m: &Mod) -> bool {
    MOVES.iter().any(|c| m.call(n::GET_CONTROL_NORMAL, &Args::new().int(0).uint(*c)).is_some_and(|r| r.float().abs() >= MEANT))
}

impl OwnPart {
    /// Each frame while the mission's script takes the stand-in for its
    /// player. `scene`: a cutscene has the screen.
    pub fn step(&mut self, m: &Mod, me: Guid, scene: bool, now: Instant) {
        if !self.watched {
            self.watched = true;
            let (watched, of) = orders::watch();
            dlog!(Info, "ownpart", "watching {watched} of {of} task natives for what the mission tells this player's ped");
        }
        if self.steered != Some(me) {
            self.steered = Some(me);
            orders::steer_mine(me);
        }
        if scene {
            self.leave();
            drop(orders::given());
            return;
        }
        if let Some(given) = orders::given() {
            self.take(m, me, given);
        }
        let at = world::coords(m, me).map(|c| [c.x, c.y, c.z]);
        if let Some(at) = at
            && let Some(order) = self.walk.take_if(|o| o.walk.done(at))
        {
            let asked = orders::stand_for(None);
            let to = order.walk.to;
            let what = order.give(m, me);
            self.posing = true;
            self.moving_since = None;
            dlog!(Info, "ownpart", "there, at {}: the ped was given {what} (the script asked after it {asked} times)", debug::a3(to));
        }
        if !self.posing {
            return;
        }
        if !wants_to_move(m) {
            self.moving_since = None;
            return;
        }
        let since = *self.moving_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= MEANT_FOR {
            self.posing = false;
            self.broken += 1;
            world::ease_off(m, me);
            orders::stand_for(Some(orders::STATUS_OTHER));
            dlog!(Info, "ownpart", "this player walked out of what the mission had their ped do");
        }
    }

    fn take(&mut self, m: &Mod, me: Guid, given: Given) {
        let task = n::name_of(given.task).map_or_else(|| format!("{:016x}", given.task), str::to_owned);
        let company = given.company;
        let id = given.task;
        let at = world::coords(m, me).map(|c| [c.x, c.y, c.z]);
        let order = at.and_then(|at| Order::new(given, at).filter(|o| !o.walk.done(at)));
        let again = matches!((&self.walk, &order), (Some(a), Some(b)) if a.walk.same_spot(b.walk.to));
        self.walk = None;
        self.moving_since = None;
        match fate(id, company.is_some(), order.is_some()) {
            Fate::Scene => {
                self.leave();
                dlog!(Info, "ownpart", "the mission has this player's ped in a scene");
            }
            Fate::Theirs => {
                self.posing = false;
                self.kept += 1;
                orders::stand_for(Some(company.map_or_else(|| order.as_ref().map_or(orders::STATUS_OTHER, Order::status), |c| c.status())));
                world::ease_off(m, me);
                if !again {
                    dlog!(Info, "ownpart", "the mission told this player's ped to {}: left to the player", match (&order, &company) {
                        (Some(o), _) => format!("walk to {} ({task}: {})", debug::a3(o.walk.to), o.describe()),
                        (None, Some(c)) => format!("{:?} {} ({task})", c.kind, c.with),
                        _ => task,
                    });
                }
                self.walk = order;
            }
            Fate::Pose => {
                // It stands in for nothing while the ped does as told.
                orders::stand_for(None);
                self.posing = true;
                dlog!(Info, "ownpart", "the mission gave this player's ped {task}: it does it until they move");
            }
        }
    }

    /// The scene, or nobody, has the ped.
    fn leave(&mut self) {
        orders::stand_for(None);
        self.walk = None;
        self.posing = false;
        self.moving_since = None;
    }

    /// The mission is over.
    pub fn end(&mut self) {
        if self.steered.take().is_some() {
            orders::steer(None);
            self.leave();
            drop(orders::given());
            dlog!(Info, "ownpart", "over: {} orders left to the player, {} poses walked out of", self.kept, self.broken);
        }
    }
}

/// Whether a task with this status is under way: 1 is at it, 8 is none.
/// Scripts test 10 only together with 1, so it is read as about to start.
fn under_way(status: i32) -> bool {
    matches!(status, 1 | 10)
}

/// Whether the mission's script has `ped` in, or on the way into, a scene.
pub fn acts(m: &Mod, ped: Guid) -> bool {
    m.call(n::GET_SCRIPT_TASK_STATUS, &Args::new().guid(ped).int(orders::STATUS_ANIM_SCENE).int(0)).is_some_and(|r| under_way(r.int()))
}

/// In a watcher: an order to a player's ped counts when the mission's script
/// gave it.
pub fn counts() -> bool {
    host::told_script_calls()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone::joaat;

    #[test]
    fn only_a_scene_under_way_keeps_the_stand_in() {
        assert!(under_way(1) && under_way(10));
        assert!(!under_way(8) && !under_way(7) && !under_way(0), "none, or over: they follow the player again");
    }

    #[test]
    fn walks_and_company_are_the_players_and_scenes_are_not() {
        assert_eq!(fate(n::TASK_ENTER_ANIM_SCENE, false, false), Fate::Scene);
        assert_eq!(fate(n::TASK_FOLLOW_NAV_MESH_TO_COORD, false, true), Fate::Theirs);
        assert_eq!(fate(n::TASK_PERFORM_SEQUENCE, false, true), Fate::Theirs);
        assert_eq!(fate(n::TASK_GO_TO_ENTITY, true, false), Fate::Theirs);
        assert_eq!(fate(n::TASK_USE_SCENARIO_POINT, false, false), Fate::Pose);
        assert_eq!(fate(n::TASK_FOLLOW_NAV_MESH_TO_COORD, false, false), Fate::Pose, "they stand there already");
    }

    #[test]
    fn the_move_controls_hash_as_the_scripts_have_them() {
        assert_eq!(["INPUT_MOVE_LR", "INPUT_MOVE_UD"].map(joaat), MOVES);
    }
}
