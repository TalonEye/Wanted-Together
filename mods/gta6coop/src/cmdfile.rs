//! Commands from a file, for tests with nobody at the keyboard.
//!
//! Once a second the mod looks for `commands.txt` in its data folder. Each
//! line of it is run as a `mod coop` command (`host`, `join 127.0.0.1`,
//! `companion always`), in order, and the file is deleted. A test script
//! writes the file; nothing else does, so an ordinary game never has one.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The file, in the mod's data folder.
const FILE: &str = "commands.txt";
const EVERY: Duration = Duration::from_secs(1);

static LOOKED: Mutex<Option<Instant>> = Mutex::new(None);

/// The commands waiting in the file, each as its words; the file is gone after.
pub(crate) fn take() -> Vec<Vec<String>> {
    let now = Instant::now();
    {
        let Ok(mut looked) = LOOKED.lock() else { return Vec::new() };
        if looked.is_some_and(|t| now.saturating_duration_since(t) < EVERY) {
            return Vec::new();
        }
        *looked = Some(now);
    }
    let path = crate::host::data_folder().join(FILE);
    let Ok(text) = std::fs::read_to_string(&path) else { return Vec::new() };
    let _ = std::fs::remove_file(&path);
    lines(&text)
}

/// The commands of a file's text: one a line, without `mod coop` if it is
/// there; empty lines and `#` comments are skipped.
fn lines(text: &str) -> Vec<Vec<String>> {
    text.lines()
        .map(|l| l.trim().trim_start_matches('\u{feff}'))
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.strip_prefix("mod coop").unwrap_or(l).split_whitespace().map(str::to_owned).collect::<Vec<_>>())
        .filter(|w: &Vec<String>| !w.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_one_command_a_line_without_comments() {
        let got = lines("# start\nhost\n\n  mod coop join 127.0.0.1  \ncompanion always\n");
        assert_eq!(got, vec![vec!["host".to_owned()], vec!["join".to_owned(), "127.0.0.1".to_owned()], vec!["companion".to_owned(), "always".to_owned()]]);
    }
}
