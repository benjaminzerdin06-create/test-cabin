//! The private network that links the VMs to each other.
//!
//! Each VM gets a third network card that sends its packets over UDP to a
//! small switch process on this PC, which passes them on to every other VM.
//! QEMU's own multicast network does not work on Windows, so Test Cabin brings
//! this switch itself. It only listens on 127.0.0.1, has no route to the real
//! network, and exits once no VM is running.

use std::fs::{self, File};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::vm::{self, Vm};

/// The private network is 10.0.0.0/24. The main VM is always 10.0.0.1.
pub const PREFIX: &str = "10.0.0";

/// The argument that turns `cabin.exe` or `test-cabin.exe` into the switch.
pub const SWITCH_ARG: &str = "lan-switch";

/// How long the switch waits for the first VM before it gives up.
const STARTUP_GRACE: Duration = Duration::from_secs(60);

fn lock_file(dir: &Path) -> PathBuf {
    dir.join("run").join("lan-switch.lock")
}
/// Held while a VM gets its address and starts.
pub(crate) fn start_lock(dir: &Path) -> PathBuf {
    dir.join("run").join("lan.lock")
}
fn port_file(dir: &Path) -> PathBuf {
    dir.join("run").join("lan-switch.port")
}

/// The switch's port, after starting it if it is not running. `dir` is the
/// `.cabin` folder.
pub(crate) fn ensure_switch(dir: &Path) -> Result<u16> {
    if let Some(port) = running_switch(dir)? {
        return Ok(port);
    }
    let _ = fs::remove_file(port_file(dir));
    let exe = std::env::current_exe()?;
    let line = format!("\"{}\" {SWITCH_ARG} \"{}\"", exe.display(), dir.display());
    vm::start_hidden(&line, &dir.join("run"))?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if let Some(port) = running_switch(dir)? {
            return Ok(port);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("the private network switch did not start")
}

/// The port of the switch, if one runs. The switch holds its lock file for
/// as long as it lives.
fn running_switch(dir: &Path) -> Result<Option<u16>> {
    let lock = File::create(lock_file(dir))?;
    if lock.try_lock().is_ok() {
        return Ok(None);
    }
    Ok(fs::read_to_string(port_file(dir))
        .ok()
        .and_then(|text| text.trim().parse().ok()))
}

/// Runs the switch until no VM has been running for a while. Called by the
/// binaries when they are started with [`SWITCH_ARG`].
pub fn serve(dir: &Path) -> Result<()> {
    let lock = File::create(lock_file(dir))?;
    if lock.try_lock().is_err() {
        // Another switch already runs.
        return Ok(());
    }
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    socket.set_read_timeout(Some(Duration::from_millis(500)))?;
    fs::write(port_file(dir), socket.local_addr()?.port().to_string())?;

    let home = dir.parent().context("no home folder")?;
    let mut peers: Vec<u16> = Vec::new();
    let mut refreshed = Instant::now() - Duration::from_secs(10);
    let mut last_seen_vm = Instant::now();
    let mut seen_any = false;
    let mut buffer = vec![0; 65536];
    loop {
        if refreshed.elapsed() >= Duration::from_secs(1) {
            peers = lan_ports(home);
            refreshed = Instant::now();
            if peers.is_empty() {
                let grace = if seen_any {
                    Duration::from_secs(5)
                } else {
                    STARTUP_GRACE
                };
                // `up` holds this lock until its VM runs, so the switch never
                // leaves just as a VM is starting.
                if last_seen_vm.elapsed() > grace
                    && let Ok(starting) = File::create(start_lock(dir))
                    && starting.try_lock().is_ok()
                    && lan_ports(home).is_empty()
                {
                    let _ = fs::remove_file(port_file(dir));
                    // Before `starting` is let go, so the next VM sees no switch.
                    drop(lock);
                    return Ok(());
                }
            } else {
                seen_any = true;
                last_seen_vm = Instant::now();
            }
        }
        let (size, from) = match socket.recv_from(&mut buffer) {
            Ok(received) => received,
            // Windows reports a VM that went away as a reset on the next read.
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::ConnectionReset
                ) =>
            {
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        // Only VMs started by Test Cabin may use the switch.
        if !from.ip().is_loopback() || !peers.contains(&from.port()) {
            continue;
        }
        for &port in &peers {
            if port != from.port() {
                let to = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
                let _ = socket.send_to(&buffer[..size], to);
            }
        }
    }
}

/// The UDP ports of the running VMs' private network cards.
fn lan_ports(home: &Path) -> Vec<u16> {
    let Ok(names) = Vm::names(home) else {
        return Vec::new();
    };
    names
        .iter()
        .filter_map(|name| vm::running_state(home, name))
        .filter_map(|state| state.lan.map(|lan| lan.port))
        .collect()
}

/// The lowest free address for a VM. `used` holds the last numbers of the
/// addresses in use.
pub(crate) fn free_host(name: &str, used: &[u8]) -> Result<u8> {
    if name == vm::MAIN {
        return Ok(1);
    }
    (2..=254)
        .find(|n| !used.contains(n))
        .context("the private network is full")
}

/// A network card address that differs between the VMs on the private network.
pub(crate) fn mac(host: u8) -> String {
    format!("52:54:00:ca:b3:{host:02x}")
}

/// Gives the private network card its address inside the VM.
pub(crate) fn guest_script(host: u8) -> String {
    format!(
        "set -e; i=$(ip -o link | awk -F': ' '/{mac}/ {{ print $2 }}'); \
         test -n \"$i\"; sudo ip addr flush dev \"$i\"; \
         sudo ip addr add {PREFIX}.{host}/24 dev \"$i\"; sudo ip link set \"$i\" up",
        mac = mac(host)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hands_out_addresses() {
        assert_eq!(free_host("main", &[1, 2]).unwrap(), 1);
        assert_eq!(free_host("client", &[1]).unwrap(), 2);
        assert_eq!(free_host("client", &[1, 2, 4]).unwrap(), 3);
        let full: Vec<u8> = (1..=254).collect();
        assert!(free_host("client", &full).is_err());
    }

    #[test]
    fn each_vm_gets_its_own_card() {
        assert_eq!(mac(2), "52:54:00:ca:b3:02");
        assert_ne!(mac(2), mac(3));
        assert!(guest_script(3).contains("10.0.0.3/24"));
        assert!(guest_script(3).contains("52:54:00:ca:b3:03"));
    }
}
