//! `cabin`: the command line Claude uses to drive Test Cabin.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use cabin_core::input::Point;
use cabin_core::report::{Kind, Reports};
use cabin_core::{apps, config, config::Config, control, doctor, ssh, vm::Disk, vm::Vm};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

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
    /// Build the Debian VM from the downloaded image. Needed once. Running it
    /// again deletes snapshots and build tools.
    Setup(Speed),
    /// Start the VM.
    Up {
        /// Give the VM the RAM this app needs.
        #[arg(long, conflicts_with = "ram")]
        app: Option<String>,
        /// RAM in MB.
        #[arg(long, default_value_t = 768, value_parser = clap::value_parser!(u32).range(256..=65536))]
        ram: u32,
        #[command(flatten)]
        speed: Speed,
    },
    /// Shut the VM down.
    Down,
    /// Throw away every change since setup. Leaves the VM off.
    Reset,
    /// Show whether the VM is running and how much RAM it uses.
    Status,
    /// Plug the VM's internet link in or out.
    Network {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Save and restore states of the VM's disk. The VM must be off.
    #[command(subcommand)]
    Snapshot(Snapshot),
    /// Record a test. Commands in between are added to the report.
    #[command(subcommand)]
    Test(Test),
    /// Run a command in the VM, like `cabin exec "free -h"`.
    Exec {
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Build an app from cabin.toml inside the VM. The VM must be off.
    Build { name: String },
    /// Copy a built app into the running VM and start it.
    Open { name: String },
    /// Start an app on the VM's screen, like `cabin launch editor "xterm -e nano"`.
    Launch {
        name: String,
        /// A shell command line.
        command: String,
    },
    /// List launched apps with their state and exit code.
    Ps,
    /// Print what a launched app wrote.
    Logs {
        name: String,
        #[arg(long, default_value_t = 200)]
        lines: u32,
    },
    /// Stop a launched app and everything it started.
    Kill { name: String },
    /// List the windows on the VM's screen.
    Windows,
    /// Save a PNG of the VM's screen.
    Screenshot { file: PathBuf },
    /// Move the virtual mouse.
    Move { x: u32, y: u32 },
    /// Click with the virtual mouse.
    Click {
        x: u32,
        y: u32,
        #[arg(long, default_value = "left", value_parser = ["left", "middle", "right"])]
        button: String,
        /// 2 for a double click.
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=3))]
        times: u32,
    },
    /// Drag from one point to another with the left button.
    Drag {
        x: u32,
        y: u32,
        to_x: u32,
        to_y: u32,
    },
    /// Turn the wheel: positive scrolls down, negative up.
    Scroll {
        x: u32,
        y: u32,
        #[arg(allow_negative_numbers = true, value_parser = clap::value_parser!(i32).range(-100..=100))]
        notches: i32,
    },
    /// Press a key or combination, like `ctrl+s` or `enter`.
    Key { combo: String },
    /// Type text as on a US keyboard.
    Type { text: String },
}

#[derive(Subcommand)]
enum Snapshot {
    List,
    Save {
        name: String,
    },
    /// Replace the VM's disk with a snapshot.
    Restore {
        name: String,
    },
    Delete {
        name: String,
    },
}

#[derive(Subcommand)]
enum Test {
    Start {
        name: String,
    },
    /// Note whether the app did what it should, with a screenshot.
    Check {
        text: String,
        /// It did not.
        #[arg(long)]
        fail: bool,
    },
    /// Write the report. Exits with 1 if a check failed.
    Finish,
}

impl Cmd {
    /// Commands that belong in a test report.
    fn is_action(&self) -> bool {
        !matches!(
            self,
            Self::Doctor
                | Self::Apps
                | Self::Status
                | Self::Ps
                | Self::Logs { .. }
                | Self::Windows
                | Self::Screenshot { .. }
                | Self::Snapshot(Snapshot::List)
                | Self::Test(_)
        )
    }
}

#[derive(clap::Args)]
struct Speed {
    /// Run without the Windows hypervisor. Very slow.
    #[arg(long)]
    emulate: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
    let action = cli.command.is_action();
    let home = cli.home.clone().or_else(locate_home);
    let home = home.filter(|_| action);
    let args: Vec<_> = std::env::args().skip(1).filter(|a| a != "--json").collect();
    let allowed = home.as_deref().map_or(Ok(()), control::ensure_allowed);
    if let (Some(home), Ok(())) = (&home, &allowed) {
        control::note_action(home, &args.join(" "));
    }
    let result = allowed.and_then(|()| run(cli));
    if let Some(home) = home {
        let reports = Reports::new(&home);
        if reports.active().is_some() {
            let ok = matches!(result, Ok(0));
            if let Err(error) = reports.add(Kind::Action, &args.join(" "), ok, None) {
                eprintln!("could not add this to the test report: {error:#}");
            }
        }
    }
    match result {
        Ok(code) => ExitCode::from(code),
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

/// Returns the exit code.
fn run(cli: Cli) -> Result<u8> {
    let home = match cli.home {
        Some(home) => home,
        None => locate_home().context("cabin.toml not found; pass --home")?,
    };
    let config = Config::load(&home)?;
    let say = |value: Value, text: &str| {
        if cli.json {
            println!("{value}");
        } else {
            println!("{text}");
        }
    };
    match cli.command {
        Cmd::Doctor => {
            let checks = doctor::run(&home);
            let ok = checks.iter().all(|c| c.ok);
            let lines: Vec<_> = checks
                .iter()
                .map(|c| {
                    let mark = if c.ok { "ok     " } else { "MISSING" };
                    format!("{mark} {:<13} {}", c.name, c.detail)
                })
                .collect();
            say(json!({ "ok": ok, "checks": checks }), &lines.join("\n"));
            return Ok(u8::from(!ok));
        }
        Cmd::Apps => {
            let mut list = Vec::new();
            let mut lines = Vec::new();
            for (name, app) in &config.apps {
                let ram = config.ram_for(app);
                list.push(json!({ "name": name, "ram_mb": ram }));
                lines.push(format!("{name:<14} {ram} MB"));
            }
            say(json!({ "apps": list }), &lines.join("\n"));
        }
        Cmd::Setup(speed) => {
            let mut vm = Vm::new(&home, config)?;
            vm.emulate = speed.emulate;
            eprintln!("Setting up Debian. This takes a few minutes.");
            vm.setup()?;
            say(
                json!({ "ok": true }),
                "The VM is ready. Start it with `cabin up`.",
            );
        }
        Cmd::Up { app, ram, speed } => {
            let ram = match app {
                Some(name) => {
                    let app = config.apps.get(&name);
                    config.ram_for(app.with_context(|| format!("no app called {name}"))?)
                }
                None => ram,
            };
            let mut vm = Vm::new(&home, config)?;
            vm.emulate = speed.emulate;
            let state = vm.up(ram, Disk::Work)?;
            let text = format!("The VM is running with {ram} MB of RAM.");
            say(serde_json::to_value(state)?, &text);
        }
        Cmd::Down => {
            Vm::new(&home, config)?.down()?;
            say(json!({ "ok": true }), "The VM is off.");
        }
        Cmd::Reset => {
            Vm::new(&home, config)?.reset()?;
            say(json!({ "ok": true }), "The VM is clean again, and off.");
        }
        Cmd::Status => {
            let vm = Vm::new(&home, config)?;
            if !vm.is_running() {
                say(json!({ "running": false }), "The VM is off.");
                return Ok(0);
            }
            let state = vm.state()?;
            let out = vm.ssh("free -m | awk '/^Mem/ { print $3 }'")?.output()?;
            let used: u32 = String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse()
                .context("the VM is running but does not answer")?;
            let text = format!("The VM is running and uses {used} of {} MB.", state.ram_mb);
            say(
                json!({ "running": true, "used_mb": used, "vm": state }),
                &text,
            );
        }
        Cmd::Network { state } => {
            Vm::new(&home, config)?.set_online(state == "on")?;
            say(json!({ "ok": true }), &format!("The network is {state}."));
        }
        Cmd::Snapshot(command) => {
            let vm = Vm::new(&home, config)?;
            let text = match command {
                Snapshot::List => {
                    let mut list = Vec::new();
                    let mut lines = Vec::new();
                    for (name, size) in vm.snapshots()? {
                        lines.push(format!("{name:<20} {size} MB"));
                        list.push(json!({ "name": name, "size_mb": size }));
                    }
                    say(json!({ "snapshots": list }), &lines.join("\n"));
                    return Ok(0);
                }
                Snapshot::Save { name } => {
                    vm.save_snapshot(&name)?;
                    format!("Saved {name}.")
                }
                Snapshot::Restore { name } => {
                    vm.restore_snapshot(&name)?;
                    format!("Restored {name}. Start the VM with `cabin up`.")
                }
                Snapshot::Delete { name } => {
                    vm.delete_snapshot(&name)?;
                    format!("Deleted {name}.")
                }
            };
            say(json!({ "ok": true }), &text);
        }
        Cmd::Test(command) => {
            let reports = Reports::new(&home);
            match command {
                Test::Start { name } => {
                    let dir = reports.start(&name)?;
                    say(json!({ "dir": dir }), &format!("Recording {name}."));
                }
                Test::Check { text, fail } => {
                    let dir = reports
                        .active()
                        .context("run `cabin test start NAME` first")?;
                    let shot = format!("{}.png", Reports::steps(&dir)?.len());
                    // A crashed VM is a result too, so the picture is optional.
                    let taken = Vm::new(&home, config)
                        .and_then(|vm| vm.input()?.screenshot(&dir.join(&shot)))
                        .is_ok();
                    reports.add(Kind::Check, &text, !fail, taken.then_some(shot))?;
                    say(json!({ "ok": true, "screenshot": taken }), "Noted.");
                }
                Test::Finish => {
                    let summary = reports.finish()?;
                    let text = format!(
                        "{} passed, {} failed. Report: {}",
                        summary.passed,
                        summary.failed,
                        summary.report.display()
                    );
                    let code = u8::from(summary.failed > 0);
                    say(serde_json::to_value(summary)?, &text);
                    return Ok(code);
                }
            }
        }
        Cmd::Exec { command } => {
            let mut ssh = Vm::new(&home, config)?.ssh(&ssh::join(&command))?;
            if !cli.json {
                let code = ssh.status()?.code().unwrap_or(255);
                ensure!(
                    code != 255,
                    "the VM does not answer, or the command returned 255"
                );
                return Ok(u8::try_from(code).unwrap_or(255));
            }
            let out = ssh.output()?;
            let code = out.status.code().unwrap_or(255);
            println!(
                "{}",
                json!({
                    "exit_code": code,
                    "stdout": String::from_utf8_lossy(&out.stdout),
                    "stderr": String::from_utf8_lossy(&out.stderr),
                })
            );
            return Ok(u8::try_from(code).unwrap_or(255));
        }
        Cmd::Build { name } => {
            eprintln!("Building {name}. The first build takes several minutes.");
            let log = Vm::new(&home, config)?.build(&name)?;
            let text = format!("Built {name}. Open it with `cabin open {name}`.");
            say(json!({ "ok": true, "log": log }), &text);
        }
        Cmd::Open { name } => {
            Vm::new(&home, config)?.open(&name)?;
            say(json!({ "ok": true }), &format!("Started {name}."));
        }
        Cmd::Launch { name, command } => {
            let script = apps::launch(&name, &command)?;
            Vm::new(&home, config)?.output(&script)?;
            say(json!({ "ok": true }), &format!("Started {name}."));
        }
        Cmd::Kill { name } => {
            Vm::new(&home, config)?.output(&apps::stop(&name)?)?;
            say(json!({ "ok": true }), &format!("Stopped {name}."));
        }
        Cmd::Logs { name, lines } => {
            let text = Vm::new(&home, config)?.output(&apps::logs(&name, lines)?)?;
            say(json!({ "log": text }), text.trim_end());
        }
        Cmd::Ps => {
            let text = Vm::new(&home, config)?.output(apps::LIST)?;
            let list = rows(&text, ["name", "state", "exit_code"]);
            say(json!({ "apps": list }), text.trim_end());
        }
        Cmd::Windows => {
            let text = Vm::new(&home, config)?.output(apps::WINDOWS)?;
            let list = rows(&text, ["id", "x", "y", "width", "height", "title"]);
            say(json!({ "windows": list }), text.trim_end());
        }
        Cmd::Screenshot { file } => {
            Vm::new(&home, config)?.input()?.screenshot(&file)?;
            let file = std::path::absolute(file)?;
            say(json!({ "file": file }), &file.display().to_string());
        }
        Cmd::Move { x, y } => {
            Vm::new(&home, config)?.input()?.move_to(Point { x, y })?;
            say(json!({ "ok": true }), "Moved.");
        }
        Cmd::Click {
            x,
            y,
            button,
            times,
        } => {
            let mut input = Vm::new(&home, config)?.input()?;
            input.click(Point { x, y }, &button, times)?;
            say(json!({ "ok": true }), "Clicked.");
        }
        Cmd::Drag { x, y, to_x, to_y } => {
            let mut input = Vm::new(&home, config)?.input()?;
            input.drag(Point { x, y }, Point { x: to_x, y: to_y })?;
            say(json!({ "ok": true }), "Dragged.");
        }
        Cmd::Scroll { x, y, notches } => {
            let mut input = Vm::new(&home, config)?.input()?;
            input.scroll(Point { x, y }, notches)?;
            say(json!({ "ok": true }), "Scrolled.");
        }
        Cmd::Key { combo } => {
            Vm::new(&home, config)?.input()?.key(&combo)?;
            say(json!({ "ok": true }), "Pressed.");
        }
        Cmd::Type { text } => {
            Vm::new(&home, config)?.input()?.type_text(&text)?;
            say(json!({ "ok": true }), "Typed.");
        }
    }
    Ok(0)
}

/// Turns lines of space-separated values into objects. The last value may
/// contain spaces, and numbers become JSON numbers.
fn rows<const N: usize>(text: &str, names: [&str; N]) -> Vec<Value> {
    text.lines()
        .map(|line| {
            let values = line.splitn(N, ' ');
            let row = names.iter().zip(values).map(|(name, value)| {
                let number = value.parse::<i64>().ok().filter(|_| *name != "title");
                let value = number.map_or_else(|| json!(value), |n| json!(n));
                ((*name).to_owned(), value)
            });
            Value::Object(row.collect())
        })
        .collect()
}

/// Looks upward from the current folder, then from where cabin.exe is.
fn locate_home() -> Option<PathBuf> {
    [std::env::current_dir(), std::env::current_exe()]
        .into_iter()
        .flatten()
        .find_map(|start| config::find_home(&start))
}
