//! `cabin`: the command line Claude uses to drive Test Cabin.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use cabin_core::{config, config::Config, doctor};
use clap::{Parser, Subcommand};
use serde_json::json;

#[derive(Parser)]
#[command(name = "cabin", version, about = "Test apps in a lightweight Linux VM")]
struct Cli {
    /// Folder that holds cabin.toml. Found automatically by default.
    #[arg(long, env = "CABIN_HOME", global = true)]
    home: Option<PathBuf>,
    /// Print JSON instead of text.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Check that this PC has what the VM needs.
    Doctor,
    /// List the apps and the RAM the VM gets for each.
    Apps,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
    match run(cli) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            if json {
                println!("{}", json!({ "error": format!("{error:#}") }));
            } else {
                eprintln!("error: {error:#}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<bool> {
    let home = match cli.home {
        Some(home) => home,
        None => locate_home().context("cabin.toml not found; pass --home")?,
    };
    let config = Config::load(&home)?;
    match cli.command {
        Cmd::Doctor => {
            let checks = doctor::run(&home);
            let ok = checks.iter().all(|c| c.ok);
            if cli.json {
                println!("{}", json!({ "ok": ok, "checks": checks }));
            } else {
                for c in &checks {
                    let mark = if c.ok { "ok     " } else { "MISSING" };
                    println!("{mark} {:<13} {}", c.name, c.detail);
                }
            }
            Ok(ok)
        }
        Cmd::Apps => {
            let apps: Vec<_> = config
                .apps
                .iter()
                .map(|(name, app)| (name, config.ram_for(app)))
                .collect();
            if cli.json {
                let list: Vec<_> = apps
                    .iter()
                    .map(|(name, ram)| json!({ "name": name, "ram_mb": ram }))
                    .collect();
                println!("{}", json!({ "apps": list }));
            } else {
                for (name, ram) in apps {
                    println!("{name:<14} {ram} MB");
                }
            }
            Ok(true)
        }
    }
}

/// Looks upward from the current folder, then from where cabin.exe is.
fn locate_home() -> Option<PathBuf> {
    [std::env::current_dir(), std::env::current_exe()]
        .into_iter()
        .flatten()
        .find_map(|start| config::find_home(&start))
}
