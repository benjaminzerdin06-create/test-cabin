//! Creates, starts, stops and resets the VM.
//!
//! `base.qcow2` is Debian after setup and is never written again. `work.qcow2`
//! holds every change on top of it, so a reset only replaces that one file.
//!
//! Several VMs can run at once. The main VM lives in `.cabin` itself, every
//! other one in `.cabin/vms/NAME` with its own `work.qcow2` on the same base.

use std::fs::{self, File};
use std::net::{TcpListener, UdpSocket};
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
use crate::{doctor, lan, process, ssh};

/// The VM that commands use unless they name another.
pub const MAIN: &str = "main";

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
    /// Which VM this is.
    #[serde(default = "main_name")]
    pub name: String,
    /// Its card on the private network between the VMs.
    #[serde(default)]
    pub lan: Option<Lan>,
}

/// A VM's place on the private network.
#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub struct Lan {
    /// The last number of its address, 10.0.0.N.
    pub host: u8,
    /// The UDP port on 127.0.0.1 that its card sends from.
    pub port: u16,
}

impl Lan {
    pub fn address(&self) -> String {
        format!("{}.{}", lan::PREFIX, self.host)
    }
}

fn main_name() -> String {
    MAIN.to_owned()
}

pub struct Vm {
    /// `.cabin`: the base, build disk, built apps and snapshots, shared by all.
    pub(crate) dir: PathBuf,
    /// This VM's own folder: `.cabin` for the main VM.
    own: PathBuf,
    name: String,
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
    /// The private network: its card and the switch's port.
    lan: Option<(Lan, u16)>,
}

impl Vm {
    /// The main VM.
    pub fn new(home: &Path, config: Config) -> Result<Self> {
        Self::named(home, config, MAIN)
    }

    /// The VM called `name`. It is created when it first starts.
    pub fn named(home: &Path, config: Config, name: &str) -> Result<Self> {
        check_name(name)?;
        let home = std::path::absolute(home)?;
        let dir = home.join(".cabin");
        let own = own_dir(&dir, name);
        fs::create_dir_all(dir.join("run"))?;
        fs::create_dir_all(own.join("run"))?;
        Ok(Self {
            qemu: doctor::find_qemu(&home).context("QEMU is not installed")?,
            dir,
            own,
            name: name.to_owned(),
            config,
            emulate: false,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Every VM that was ever started, the main one first.
    pub fn names(home: &Path) -> Result<Vec<String>> {
        let mut names = vec![MAIN.to_owned()];
        let vms = home.join(".cabin").join("vms");
        if vms.is_dir() {
            let mut others = Vec::new();
            for entry in fs::read_dir(vms)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if entry.file_type()?.is_dir() && check_name(&name).is_ok() {
                    others.push(name);
                }
            }
            others.sort();
            names.extend(others);
        }
        Ok(names)
    }

    /// The states of the VMs that are running now.
    pub fn running(home: &Path) -> Vec<State> {
        Self::names(home)
            .unwrap_or_default()
            .iter()
            .filter_map(|name| running_state(home, name))
            .collect()
    }

    fn base(&self) -> PathBuf {
        self.dir.join("base.qcow2")
    }
    pub(crate) fn disk(&self, disk: Disk) -> PathBuf {
        match disk {
            Disk::Work => self.own.join("work.qcow2"),
            Disk::Build => self.dir.join("build.qcow2"),
        }
    }
    fn key(&self) -> PathBuf {
        self.dir.join("ssh-key")
    }
    fn run_file(&self, name: &str) -> PathBuf {
        self.own.join("run").join(name)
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

    fn ensure_main(&self, what: &str) -> Result<()> {
        ensure!(
            self.name == MAIN,
            "{what} only runs on the main VM; leave out --vm"
        );
        Ok(())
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
        self.ensure_main("setup")?;
        let _lock = self.lock()?;
        let home = self.dir.parent().context("no home folder")?;
        ensure!(
            Self::running(home).is_empty(),
            "stop every VM first: `cabin down --all`"
        );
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
            lan: None,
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
        let others = self.dir.join("vms");
        if others.exists() {
            fs::remove_dir_all(others)?;
        }
        if self.snapshot_dir().exists() {
            fs::remove_dir_all(self.snapshot_dir())?;
        }
        fs::rename(&compact, self.base())?;
        remove(&building)?;
        self.new_disk(Disk::Work)
    }

    /// Starts the VM and waits until it accepts commands.
    pub fn up(&self, ram_mb: u32, disk: Disk) -> Result<State> {
        if disk == Disk::Build {
            // There is one build disk, and two VMs on it would destroy it.
            self.ensure_main("building")?;
        }
        let lock = self.lock()?;
        ensure!(
            !self.is_running(),
            "the VM {} is already running",
            self.name
        );
        ensure!(self.base().is_file(), "run `cabin setup` first");
        if !self.disk(disk).is_file() {
            self.new_disk(disk)?;
        }
        // Held until this VM's address is written down, so that two VMs
        // starting at once do not get the same one.
        let lan_lock = File::create(self.dir.join("run").join("lan.lock"))?;
        lan_lock.lock()?;
        let lan = match disk {
            Disk::Work => {
                let home = self.dir.parent().context("no home folder")?;
                let used: Vec<u8> = Self::running(home)
                    .iter()
                    .filter_map(|state| state.lan.map(|lan| lan.host))
                    .collect();
                let card = Lan {
                    host: lan::free_host(&self.name, &used)?,
                    port: free_udp_port()?,
                };
                Some((card, lan::ensure_switch(&self.dir)?))
            }
            // The build VM needs no other VMs.
            Disk::Build => None,
        };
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
            name: self.name.clone(),
            lan: lan.map(|(card, _)| card),
        };
        fs::write(self.run_file("state.json"), serde_json::to_vec(&state)?)?;
        self.launch(&Launch {
            disk: &self.disk(disk),
            seed: None,
            ram_mb,
            cores: state.cores,
            ssh_port: state.ssh_port,
            lan,
        })?;
        drop(lan_lock);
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
                if let Some(card) = state.lan {
                    self.output(&lan::guest_script(card.host))
                        .context("could not connect the VM to the private network")?;
                }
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
        // Relative to the new file, so the folder can still be moved.
        let base = if file.parent() == Some(self.dir.as_path()) {
            "base.qcow2"
        } else {
            "../../base.qcow2"
        };
        self.qemu_img(&overlay, &[Path::new(base), &file])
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
        // QEMU looks for some of its files in its folder first.
        start_hidden(&line, &self.own.join("run")).context("could not start QEMU")?;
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
        add("-name", &format!("test-cabin-{}", self.name));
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
        if let Some((card, switch)) = launch.lan {
            // Only reaches the other VMs, through the switch on 127.0.0.1.
            let link = format!(
                "socket,id=lan,udp=127.0.0.1:{switch},localaddr=127.0.0.1:{}",
                card.port
            );
            add("-netdev", &link);
            let device = format!("virtio-net-pci,netdev=lan,mac={}", lan::mac(card.host));
            add("-device", &device);
        }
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

/// Starts a command line through Windows itself rather than as a child
/// process, so it keeps running, without a window, after this command ends.
pub(crate) fn start_hidden(line: &str, dir: &Path) -> Result<()> {
    let out = process::command("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", START_SCRIPT])
        .env("CABIN_LINE", line)
        .env("CABIN_DIR", dir)
        .output()?;
    let error = String::from_utf8_lossy(&out.stderr);
    ensure!(out.status.success(), "{}", error.trim());
    Ok(())
}

/// VM names become folder names and appear in commands.
fn check_name(name: &str) -> Result<()> {
    ensure!(
        (1..=20).contains(&name.len())
            && !name.starts_with('-')
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
        "the VM name {name:?} may only use a-z, 0-9 and dashes, up to 20"
    );
    Ok(())
}

fn own_dir(dir: &Path, name: &str) -> PathBuf {
    if name == MAIN {
        dir.to_path_buf()
    } else {
        dir.join("vms").join(name)
    }
}

/// The state of the VM called `name`, if it runs.
pub(crate) fn running_state(home: &Path, name: &str) -> Option<State> {
    let run = own_dir(&home.join(".cabin"), name).join("run");
    UnixStream::connect(run.join("qmp.sock")).ok()?;
    let state: State = serde_json::from_slice(&fs::read(run.join("state.json")).ok()?).ok()?;
    Some(State {
        name: name.to_owned(),
        ..state
    })
}

/// QEMU splits options at commas, and a doubled comma stands for a real one.
fn option_path(path: &Path) -> String {
    path.display().to_string().replace(',', ",,")
}

fn free_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

fn free_udp_port() -> Result<u16> {
    Ok(UdpSocket::bind("127.0.0.1:0")?.local_addr()?.port())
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
            own: r"X:\a,b\.cabin".into(),
            name: MAIN.into(),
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
                lan: None,
            })
            .join(" ");
        assert!(args.contains("-m 768M"));
        assert!(args.contains("-display vnc=unix:"));
        assert!(args.contains("restrict=on,hostfwd=tcp:127.0.0.1:5000-:22"));
        assert!(args.contains(r"file=X:\a,,b\work.qcow2,"));
        assert!(!args.contains("vvfat"));
        assert!(!args.contains("id=lan"));
    }

    #[test]
    fn links_vms_only_through_the_switch() {
        let vm = Vm {
            dir: r"X:\c\.cabin".into(),
            own: r"X:\c\.cabin\vms\client".into(),
            name: "client".into(),
            qemu: "qemu".into(),
            config: Config::parse(include_str!("../../../cabin.toml")).unwrap(),
            emulate: false,
        };
        let card = Lan {
            host: 2,
            port: 6001,
        };
        let args = vm
            .qemu_args(&Launch {
                disk: Path::new(r"X:\c\.cabin\vms\client\work.qcow2"),
                seed: None,
                ram_mb: 768,
                cores: 2,
                ssh_port: 5000,
                lan: Some((card, 6000)),
            })
            .join(" ");
        assert!(args.contains("-name test-cabin-client"));
        assert!(args.contains("socket,id=lan,udp=127.0.0.1:6000,localaddr=127.0.0.1:6001"));
        assert!(args.contains("netdev=lan,mac=52:54:00:ca:b3:02"));
        assert!(args.contains(r"vms\client\run\screen.sock"));
        assert_eq!(card.address(), "10.0.0.2");
    }

    #[test]
    fn checks_vm_names() {
        for good in ["main", "host", "client-2"] {
            assert!(check_name(good).is_ok(), "{good}");
        }
        for bad in ["", "Host", "a b", "../x", "-x", "a-very-long-name-for-a-vm"] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        assert_eq!(own_dir(Path::new("c"), "main"), Path::new("c"));
        assert_eq!(own_dir(Path::new("c"), "b"), Path::new("c/vms/b"));
    }
}
