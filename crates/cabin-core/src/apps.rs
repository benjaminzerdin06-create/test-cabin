//! Shell scripts that start, list, stop and read the logs of apps in the VM.
//!
//! Each app runs as a systemd user service, which keeps its output and exit
//! status and stops every process it started.

use anyhow::{Result, ensure};

use crate::ssh::quote;

fn unit(name: &str) -> Result<String> {
    ensure!(
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        "the name {name:?} may only use letters, digits, - and _"
    );
    Ok(format!("cabin-{name}.service"))
}

/// Starts `command`, a shell command line, replacing an earlier run.
pub fn launch(name: &str, command: &str) -> Result<String> {
    let unit = unit(name)?;
    Ok(format!(
        "systemctl --user stop {unit} 2>/dev/null; \
         systemctl --user reset-failed {unit} 2>/dev/null; \
         systemd-run --user --quiet --unit={unit} --property=RemainAfterExit=yes \
         --setenv=DISPLAY=:0 --working-directory=/home/claude -- bash -c {}",
        // systemd expands $ itself, and a doubled one stands for a real one.
        quote(&command.replace('$', "$$"))
    ))
}

pub fn stop(name: &str) -> Result<String> {
    let unit = unit(name)?;
    Ok(format!(
        "systemctl --user stop {unit}; systemctl --user reset-failed {unit} 2>/dev/null; true"
    ))
}

pub fn logs(name: &str, lines: u32) -> Result<String> {
    let unit = unit(name)?;
    // Only the newest run, not earlier ones with the same name.
    Ok(format!(
        "id=$(systemctl --user show -P InvocationID {unit}); \
         test -n \"$id\" || {{ echo 'that app was not launched' >&2; exit 1; }}; \
         sudo journalctl -q -o cat -n {lines} _SYSTEMD_INVOCATION_ID=$id"
    ))
}

/// Prints one `name state exit-code` line per launched app.
pub const LIST: &str = "for u in $(systemctl --user list-units --all --plain --no-legend \
    'cabin-*.service' | awk '{ print $1 }'); do \
    n=${u#cabin-}; echo \"${n%.service} $(systemctl --user show -P SubState $u) \
    $(systemctl --user show -P ExecMainStatus $u)\"; done";

/// Prints one `id x y width height title` line per visible window, without its
/// frame. Not xdotool's own position, which counts the title bar twice.
pub const WINDOWS: &str = "export DISPLAY=:0; \
    for w in $(xdotool search --onlyvisible --name '.+' 2>/dev/null); do \
    g=$(xwininfo -id $w | awk '/Absolute|Width:|Height:/ { printf \"%s \", $NF }'); \
    echo \"$w $g$(xdotool getwindowname $w)\"; done";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_inject_commands() {
        for bad in ["", "a b", "a;reboot", "$(x)", "../x"] {
            assert!(launch(bad, "true").is_err(), "{bad:?}");
            assert!(stop(bad).is_err(), "{bad:?}");
            assert!(logs(bad, 1).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn commands_reach_the_shell_unchanged() {
        let script = launch("app", "echo $HOME").unwrap();
        assert!(script.ends_with("bash -c 'echo $$HOME'"));
    }
}
