# Playing a story mission together (experimental)

Both games run the mission, and both run it as the host's character. The guest plays the other one, in
their own game, so the scenes, the objectives and the map are the game's own on both screens. Everything
here is off by default, except that the first player out of a cutscene waits for the other.

## Try it

Both need the same version of the mod and saves at the same point in the story. Back up your saves: the
game autosaves. The host plays Jason, the guest Lucia (tried only this way round).

| Host | Guest |
|---|---|
| `mod coop companion always` | `mod coop samelead on` |
| `mod coop steps on` | `mod coop samelead body on` |
| | `mod coop steps on` |

`samelead on` also agrees to being moved for the host's story: to a mission's start, and into or out of
the host's car. Without it, a guest is asked first, as with any call from the partner.

Connect, then the host walks to the mission's marker. The guest is brought to it, and their game starts
the mission too.

## How it works

- **One mission, two copies** (`samelead.rs`). The guest's mission script asks the game who its player
  is, and is told the stand-in, as the host's character. The guest's own ped is then the partner.
- **One of each character** (`leadped.rs`). The stand-in is the game's own Jason or Lucia where there is
  one, as a mission puts that ped in its player's parts.
- **The guest keeps control** (`ownpart.rs`). Walks the script gives its partner are left to the guest;
  scenes play as written.
- **On the host** (`companion.rs`, `orders.rs`), the guest is the story's own ped of their character.
- **Steps** (`steps.rs`, `host/acts.rs`). What the host does at a mission's spot, such as opening a
  window, is sent over, and the guest's script is told the same was done.
- **Waiting** (`scenewait.rs`). The first player out of a cutscene waits for the other.

`scenewatch.rs`, `soundwatch.rs` and `puppet.rs` are the tools and tests this was worked out with.
`cmdfile.rs` runs commands from a `commands.txt` in the mod's folder, for tests with nobody at the keyboard.

## Tried in the game

On two PCs on VODKA 0.9.2 (game 1.0.2.1), in one mission, `antiquesearch`, up to finding the statue:

- the guest is brought to the start, their copy starts by itself, and the opening scene plays on both;
- the first player out of that scene waits for the other (13 s in the last run);
- the window climb and letting Lucia in play on both, and both can walk afterwards;
- the host's doors, clock and date are followed.

## Not there yet

- **The statue step.** It played for the host only. The likely cause, a second Jason in the guest's
  game, is dealt with since, but the step has not been played again.
- **The last two changes have not been played:** the guest getting their character as soon as a scene
  ends (it took 26 s), and the host's stand-in standing still (it wandered off and came back).
- Copies of the host's street (`crowd`) can still land among the guest's own cars and people.
- Skipping scenes, choices, switching character in a mission, and parts of the story with only one of
  the two about. Fights and driving in a mission are little tried.
- Other missions, the host as Lucia, and Larp.
