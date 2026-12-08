//! Starts helper programs.

use std::ffi::OsStr;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The window app sets this, or every helper would flash up a console.
pub static HIDE_CONSOLES: AtomicBool = AtomicBool::new(false);

pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    if HIDE_CONSOLES.load(Ordering::Relaxed) {
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}
