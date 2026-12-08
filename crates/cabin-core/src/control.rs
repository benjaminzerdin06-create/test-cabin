//! Lets the owner see what Claude does, and stop it. Claude uses the `cabin`
//! command, which checks this before it does anything.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};

fn file(home: &Path, name: &str) -> PathBuf {
    home.join(".cabin").join("run").join(name)
}

pub fn set_paused(home: &Path, paused: bool) -> Result<()> {
    let flag = file(home, "paused");
    if paused {
        fs::create_dir_all(flag.parent().context("no folder")?)?;
        fs::write(flag, "")?;
    } else if flag.exists() {
        fs::remove_file(flag)?;
    }
    Ok(())
}

pub fn is_paused(home: &Path) -> bool {
    file(home, "paused").exists()
}

pub fn ensure_allowed(home: &Path) -> Result<()> {
    ensure!(
        !is_paused(home),
        "the owner paused Claude in the Test Cabin window. Stop here, and only \
         continue after they press Resume there"
    );
    Ok(())
}

/// Remembers the newest command for the window's banner.
pub fn note_action(home: &Path, text: &str) {
    // Only a display, so a failure must not stop the command itself.
    let _ = fs::write(file(home, "last-action"), text);
}

/// The newest command and how long ago it was.
pub fn last_action(home: &Path) -> Option<(String, Duration)> {
    let path = file(home, "last-action");
    let age = fs::metadata(&path).ok()?.modified().ok()?.elapsed().ok()?;
    Some((fs::read_to_string(path).ok()?, age))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pausing_blocks_commands() {
        let home = std::env::temp_dir().join(format!("cabin-control-{}", std::process::id()));
        assert!(ensure_allowed(&home).is_ok());
        set_paused(&home, true).unwrap();
        assert!(ensure_allowed(&home).is_err());
        set_paused(&home, false).unwrap();
        assert!(ensure_allowed(&home).is_ok());
        note_action(&home, "click 1 2");
        assert_eq!(last_action(&home).unwrap().0, "click 1 2");
        fs::remove_dir_all(home).unwrap();
    }
}
