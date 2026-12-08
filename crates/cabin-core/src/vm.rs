//! Creates, starts, stops and resets the VM.
//!
//! `base.qcow2` is Debian after setup and is never written again. `work.qcow2`
//! holds every change on top of it, so a reset only replaces that one file.

use std::fs::{self, File};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uds_windows::UnixStream;

use crate::config::Config;
use crate::input::Input;
use crate::qmp::Qmp;
use crate::screen::Screen;
use crate::{doctor, process, ssh};

const SETUP_DONE: &str = "CABIN-SETUP-OK";
const SETUP_RAM_MB: u32 = 1536;

/// Which disk the VM runs on. Both are layers on top of the same base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Disk {
    /// The clean system that apps are tested on.
    Work,
    /// Has compilers and build caches. A reset does not touch it.
    Build,
}

/// How the running VM was started.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct State {
    pub ram_mb: u32,
    pub cores: u32,
    pub ssh_port: u16,
    pub disk: Disk,
    /// Whether the internet link is plugged in.
    pub online: bool,
    pub width: u32,
    pub height: u32,
}

pub struct Vm {
    pub(crate) dir: PathBuf,
    qemu: PathBuf,
    pub(crate) config: Config,
    /// Emulate the CPU instead of using the Windows hypervisor. Very slow.
    pub emulate: bool,
}

struct Launch<'a> {
    disk: &'a Path,
    seed: Option<&'a Path>,
    ram_mb: u32,
    cores: u32,
    ssh_port: u16,
}

impl Vm {
    pub fn new(home: &Path, config: Config) -> Result<Self> {
        let home = std::path::absolute(home)?;
        let dir = home.join(".cabin");
        fs::create_dir_all(dir.join("run"))?;
        Ok(Self {
            qemu: doctor::find_qemu(&home).context("QEMU is not installed")?,
            dir,
            config,
            emulate: false,
        })
    }

    fn base(&self) -> PathBuf {
        self.dir.join("base.qcow2")
    }
    pub(crate) fn disk(&self, disk: Disk) -> PathBuf {
        self.dir.join(match disk {
            Disk::Work => "work.qcow2",
            Disk::Build => "build.qcow2",
        })
    }
    fn key(&self) -> PathBuf {
        self.dir.join("ssh-key")
    }
    fn run_file(&self, name: &str) -> PathBuf {
        self.dir.join("run").join(name)
    }
    fn serial(&self) -> PathBuf {
        self.run_file("serial.log")
    }

    /// Held while starting, stopping or changing disks. QEMU does not lock
    /// disk files on Windows, and two VMs on one disk would destroy it.
    pub(crate) fn lock(&self) -> Result<File> {
        let file = File::create(self.run_file("lock"))?;
        if file.try_lock().is_err() {
            bail!("another cabin command is starting, stopping or setting up the VM");
        }
        Ok(file)
    }

    pub fn is_running(&self) -> bool {
        UnixStream::connect(self.run_file("qmp.sock")).is_ok()
    }

    pub fn state(&self) -> Result<State> {
        ensure!(self.is_running(), "the VM is not running");
        let state = fs::read(self.run_file("state.json"))?;
        Ok(serde_json::from_slice(&state)?)
    }

    pub fn qmp(&self) -> Result<Qmp<UnixStream>> {
        Qmp::connect(&self.run_file("qmp.sock"))
    }

    /// An ssh command that runs `script` in the running VM.
    pub fn ssh(&self, script: &str) -> Result<Command> {
        Ok(ssh::command(&self.key(), self.state()?.ssh_port, script))
    }

    /// Runs `script` in the VM and returns what it printed.
    pub fn output(&self, script: &str) -> Result<String> {
        let out = self.ssh(script)?.stdin(Stdio::null()).output()?;
        let error = String::from_utf8_lossy(&out.stderr);
        ensure!(
            out.status.success(),
            "the VM reported: {}",
            if error.trim().is_empty() {
                "no answer"
            } else {
                error.trim()
            }
        );
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// The VM's virtual screen, mouse and keyboard.
    pub fn input(&self) -> Result<Input<UnixStream>> {
        self.input_on("qmp.sock")
    }

    /// The same for the window, which has its own line to QEMU so that it
    /// never keeps Claude's commands waiting.
    pub fn window_input(&self) -> Result<Input<UnixStream>> {
        self.input_on("window.sock")
    }

    fn input_on(&self, socket: &str) -> Result<Input<UnixStream>> {
        let state = self.state()?;
        Ok(Input {
            qmp: Qmp::connect(&self.run_file(socket))?,
            width: state.width,
            height: state.height,
        })
    }

    /// The VM's live picture.
    pub fn screen(&self) -> Result<Screen<UnixStream>> {
        Screen::connect(UnixStream::connect(self.run_file("screen.sock"))?)
    }

    /// Opens a Linux terminal in a new window on the PC.
    pub fn open_terminal(&self) -> Result<()> {
        ssh::terminal(&self.key(), self.state()?.ssh_port)
    }

    /// Plugs the VM's internet link in or out. Control commands keep working.
    pub fn set_online(&self, online: bool) -> Result<()> {
        let mut state = self.state()?;
        self.qmp()?
            .run("set_link", json!({ "name": "internet", "up": online }))?;
        state.online = online;
        fs::write(self.run_file("state.json"), serde_json::to_vec(&state)?)?;
        Ok(())
    }

    /// Builds the Debian base from the downloaded image. Takes a few minutes.
    /// Removes snapshots and build tools made with an older base.
    pub fn setup(&self) -> Result<()> {
        let _lock = self.lock()?;
        ensure!(!self.is_running(), "stop the VM first");
        let image = self.dir.join("downloads").join(doctor::DEBIAN_IMAGE);
        ensure!(image.is_file(), "{} is missing", image.display());

        let seed = self.run_file("seed");
        fs::create_dir_all(&seed)?;
        let key = ssh::ensure_key(&self.key())?;
        let user_data = include_str!("../../../guest/user-data").replace("@SSH_KEY@", &key);
        for (name, text) in [
            ("user-data", user_data.as_str()),
            ("meta-data", "instance-id: testcabin\n"),
            (
                "network-config",
                include_str!("../../../guest/network-config"),
            ),
            ("setup.sh", include_str!("../../../guest/setup.sh")),
        ] {
            fs::write(seed.join(name), text.replace('\r', ""))?;
        }

        let building = self.dir.join("building.qcow2");
        let size = format!("{}G", self.config.vm.disk_gb);
        self.qemu_img(&["convert", "-O", "qcow2"], &[&image, &building])?;
        self.qemu_img(&["resize", "-q"], &[&building, Path::new(&size)])?;
        self.launch(&Launch {
            disk: &building,
            seed: Some(&seed),
            ram_mb: SETUP_RAM_MB,
            cores: self.config.vm.cores,
            ssh_port: free_port()?,
        })?;

        let limit = Duration::from_secs(if self.emulate { 7200 } else { 1800 });
        if !self.wait_until_off(limit) {
            self.kill()?;
            bail!("setup took too long; see {}", self.serial().display());
        }
        let log = fs::read(self.serial())?;
        // The script's own trace also prints the marker, so match the full line.
        let done = String::from_utf8_lossy(&log)
            .lines()
            .any(|line| line.trim() == SETUP_DONE);
        ensure!(done, "setup failed; see {}", self.serial().display());

        // Copying drops the space that setup freed again.
        let compact = self.dir.join("base.new.qcow2");
        self.qemu_img(&["convert", "-O", "qcow2"], &[&building, &compact])?;
        // Layers only fit the base they were made on.
        remove(&self.disk(Disk::Work))?;
        remove(&self.disk(Disk::Build))?;
        if self.snapshot_dir().exists() {
            fs::remove_dir_all(self.snapshot_dir())?;
        }
        fs::rename(&compact, self.base())?;
        remove(&building)?;
        self.new_disk(Disk::Work)
    }

    /// Starts the VM and waits until it accepts commands.
    pub fn up(&self, ram_mb: u32, disk: Disk) -> Result<State> {
        let lock = self.lock()?;
        ensure!(!self.is_running(), "the VM is already running");
        ensure!(self.base().is_file(), "run `cabin setup` first");
        if !self.disk(disk).is_file() {
            self.new_disk(disk)?;
        }
        let state = State {
            ram_mb,
            cores: match disk {
                Disk::Work => self.config.vm.cores,
                Disk::Build => self.config.vm.build_cores,
            },
            ssh_port: free_port()?,
            disk,
            online: true,
            width: self.config.vm.width,
            height: self.config.vm.height,
        };
        fs::write(self.run_file("state.json"), serde_json::to_vec(&state)?)?;
        self.launch(&Launch {
            disk: &self.disk(disk),
            seed: None,
            ram_mb,
            cores: state.cores,
            ssh_port: state.ssh_port,
        })?;
        drop(lock);

        let limit = Duration::from_secs(if self.emulate { 900 } else { 90 });
        let start = Instant::now();
        while start.elapsed() < limit {
            ensure!(self.is_running(), "the VM stopped while starting");
            let ready = ssh::command(&self.key(), state.ssh_port, "true")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?;
            if ready.success() {
                return Ok(state);
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        let log = self.serial();
        bail!("the VM started but does not answer; see {}", log.display())
    }

    /// Shuts Debian down, or cuts the power if it does not react.
    pub fn down(&self) -> Result<()> {
        let _lock = self.lock()?;
        if !self.is_running() {
            return Ok(());
        }
        self.qmp()?.run("system_powerdown", json!({}))?;
        if self.wait_until_off(Duration::from_secs(20)) {
            return Ok(());
        }
        self.kill()
    }

    /// Throws away every change since setup. The VM is left off.
    pub fn reset(&self) -> Result<()> {
        let _lock = self.lock()?;
        ensure!(self.base().is_file(), "run `cabin setup` first");
        if self.is_running() {
            self.kill()?;
        }
        self.new_disk(Disk::Work)
    }

    fn kill(&self) -> Result<()> {
        // QEMU may close the connection before it answers.
        let _ = self.qmp()?.run("quit", json!({}));
        let off = self.wait_until_off(Duration::from_secs(10));
        ensure!(off, "QEMU did not stop");
        Ok(())
    }

    fn wait_until_off(&self, limit: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < limit {
            if !self.is_running() {
                // Give the process a moment to release its disk file.
                std::thread::sleep(Duration::from_millis(500));
                return true;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        false
    }

    fn new_disk(&self, disk: Disk) -> Result<()> {
        let file = self.disk(disk);
        remove(&file)?;
        let overlay = ["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b"];
        self.qemu_img(&overlay, &[Path::new("base.qcow2"), &file])
    }

    fn qemu_img(&self, args: &[&str], paths: &[&Path]) -> Result<()> {
        let out = process::command(self.qemu.with_file_name("qemu-img.exe"))
            .args(args)
            .args(paths)
            .output()?;
        let error = String::from_utf8_lossy(&out.stderr);
        ensure!(out.status.success(), "qemu-img failed: {}", error.trim());
        Ok(())
    }

    fn launch(&self, launch: &Launch) -> Result<()> {
        let log = self.run_file("qemu.log");
        for socket in ["qmp.sock", "window.sock", "screen.sock"] {
            remove(&self.run_file(socket))?;
        }
        remove(&self.serial())?;
        let args: Vec<_> = self
            .qemu_args(launch)
            .iter()
            .map(|arg| format!("\"{arg}\""))
            .collect();
        let line = format!(
            "cmd.exe /d /s /c \"\"{}\" {} > \"{}\" 2>&1\"",
            self.qemu.display(),
            args.join(" "),
            log.display()
        );
        // Started through Windows itself rather than as a child process, so the
        // VM keeps running, without a window, after this command ends.
        let out = process::command("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", START_SCRIPT])
            .env("CABIN_LINE", line)
            // QEMU looks for some of its files here first.
            .env("CABIN_DIR", self.dir.join("run"))
            .output()?;
        let error = String::from_utf8_lossy(&out.stderr);
        ensure!(
            out.status.success(),
            "could not start QEMU: {}",
            error.trim()
        );
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(15) {
            if self.is_running() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let text = fs::read_to_string(&log).unwrap_or_default();
        bail!("QEMU did not start: {}", text.trim())
    }

    fn qemu_args(&self, launch: &Launch) -> Vec<String> {
        let vm = &self.config.vm;
        let mut args = Vec::new();
        let mut add = |flag: &str, value: &str| args.extend([flag.to_owned(), value.to_owned()]);
        add("-name", "test-cabin");
        add("-machine", "q35");
        add("-accel", if self.emulate { "tcg" } else { "whpx" });
        add("-cpu", "max");
        add("-m", &format!("{}M", launch.ram_mb));
        add("-smp", &launch.cores.to_string());
        // No window: the PC's real mouse and keyboard do not reach the VM. The
        // picture is only offered through a socket file on this PC.
        let picture = option_path(&self.run_file("screen.sock"));
        add("-display", &format!("vnc=unix:{picture}"));
        let screen = format!("virtio-vga,xres={},yres={}", vm.width, vm.height);
        add("-device", &screen);
        add("-device", "virtio-keyboard-pci");
        add("-device", "virtio-tablet-pci");
        add("-device", "virtio-rng-pci");
        // A sound card that apps can play to, but nobody hears.
        add("-audiodev", "none,id=silent");
        add("-device", "intel-hda");
        add("-device", "hda-output,audiodev=silent");
        let control = format!(
            "user,id=ctl,restrict=on,hostfwd=tcp:127.0.0.1:{}-:22",
            launch.ssh_port
        );
        add("-netdev", &control);
        add("-device", "virtio-net-pci,netdev=ctl,mac=52:54:00:ca:b1:01");
        add("-netdev", "user,id=net,net=10.0.3.0/24");
        add(
            "-device",
            "virtio-net-pci,netdev=net,id=internet,mac=52:54:00:ca:b1:02",
        );
        let disk = option_path(launch.disk);
        add(
            "-drive",
            &format!("file={disk},format=qcow2,if=virtio,discard=unmap"),
        );
        if let Some(seed) = launch.seed {
            let seed = option_path(seed);
            add(
                "-drive",
                &format!("driver=vvfat,dir={seed},label=cidata,if=virtio,read-only=on"),
            );
        }
        add("-serial", &format!("file:{}", option_path(&self.serial())));
        for socket in ["qmp.sock", "window.sock"] {
            let socket = option_path(&self.run_file(socket));
            add("-qmp", &format!("unix:{socket},server=on,wait=off"));
        }
        args.extend(["-nodefaults".to_owned(), "-no-user-config".to_owned()]);
        args
    }
}

const START_SCRIPT: &str = "$ErrorActionPreference = 'Stop'; \
    $s = New-CimInstance -ClientOnly -ClassName Win32_ProcessStartup \
      -Property @{ ShowWindow = [uint16]0 }; \
    $r = Invoke-CimMethod -ClassName Win32_Process -MethodName Create \
      -Arguments @{ CommandLine = $env:CABIN_LINE; CurrentDirectory = $env:CABIN_DIR; ProcessStartupInformation = $s }; \
    if ($r.ReturnValue -ne 0) { throw \"Windows error $($r.ReturnValue)\" }";

/// QEMU splits options at commas, and a doubled comma stands for a real one.
fn option_path(path: &Path) -> String {
    path.display().to_string().replace(',', ",,")
}

fn free_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("could not remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_an_isolated_vm() {
        let vm = Vm {
            dir: r"X:\a,b\.cabin".into(),
            qemu: "qemu".into(),
            config: Config::parse(include_str!("../../../cabin.toml")).unwrap(),
            emulate: false,
        };
        let args = vm
            .qemu_args(&Launch {
                disk: Path::new(r"X:\a,b\work.qcow2"),
                seed: None,
                ram_mb: 768,
                cores: 2,
                ssh_port: 5000,
            })
            .join(" ");
        assert!(args.contains("-m 768M"));
        assert!(args.contains("-display vnc=unix:"));
        assert!(args.contains("restrict=on,hostfwd=tcp:127.0.0.1:5000-:22"));
        assert!(args.contains(r"file=X:\a,,b\work.qcow2,"));
        assert!(!args.contains("vvfat"));
    }
}
