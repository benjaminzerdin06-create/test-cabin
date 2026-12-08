//! Runs commands inside the VM over SSH, using the client built into Windows.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};

use crate::process;

pub const USER: &str = "claude";

fn tool(name: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    Path::new(&root).join(r"System32\OpenSSH").join(name)
}

/// Creates the key that only this Test Cabin uses, and returns its public half.
pub fn ensure_key(key: &Path) -> Result<String> {
    if !key.exists() {
        let status = process::command(tool("ssh-keygen.exe"))
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "test-cabin", "-f"])
            .arg(key)
            .stdin(Stdio::null())
            .status()
            .context("could not run ssh-keygen")?;
        ensure!(status.success(), "ssh-keygen failed");
        // ssh refuses keys that other Windows users could read.
        let user = std::env::var("USERNAME").context("USERNAME is not set")?;
        let status = process::command("icacls.exe")
            .arg(key)
            .args(["/inheritance:r", "/grant:r"])
            .arg(format!("{user}:F"))
            .stdout(Stdio::null())
            .status()?;
        ensure!(status.success(), "could not protect the SSH key");
    }
    let public = std::fs::read_to_string(key.with_extension("pub"))?;
    Ok(public.trim().to_owned())
}

/// An ssh command that runs `script` in the VM's shell.
pub fn command(key: &Path, port: u16, script: &str) -> Command {
    let mut command = process::command(tool("ssh.exe"));
    connect(&mut command, key, port);
    command.args(["-T", &format!("{USER}@127.0.0.1"), script]);
    command
}

/// Opens an interactive shell in a new console window.
pub fn terminal(key: &Path, port: u16) -> Result<()> {
    const CREATE_NEW_CONSOLE: u32 = 0x10;
    let mut command = Command::new(tool("ssh.exe"));
    connect(&mut command, key, port);
    command
        .args(["-t", &format!("{USER}@127.0.0.1")])
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()
        .context("could not open a terminal")?;
    Ok(())
}

fn connect(command: &mut Command, key: &Path, port: u16) {
    command
        // Ignore the user's own SSH settings, keys and agent.
        .args(["-F", "none", "-q", "-p", &port.to_string()])
        .arg("-i")
        .arg(key);
    for option in [
        "BatchMode=yes",
        "IdentitiesOnly=yes",
        "IdentityAgent=none",
        "ConnectTimeout=5",
        // The VM is only reachable from this PC, and its host key changes
        // whenever the base is rebuilt.
        "StrictHostKeyChecking=no",
        "UserKnownHostsFile=NUL",
        "GlobalKnownHostsFile=NUL",
    ] {
        command.args(["-o", option]);
    }
}

/// One argument is a shell script. Several are a program and its arguments.
pub fn join(args: &[String]) -> String {
    match args {
        [script] => script.clone(),
        _ => args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" "),
    }
}

pub fn quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_only_argument_lists() {
        assert_eq!(join(&["free -h | head".into()]), "free -h | head");
        assert_eq!(
            join(&["echo".into(), "it's $HOME".into()]),
            r"'echo' 'it'\''s $HOME'"
        );
    }
}
