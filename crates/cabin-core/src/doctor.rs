//! Checks that this PC has what the VM needs.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

pub const QEMU_EXE: &str = "qemu-system-x86_64.exe";
pub const DEBIAN_IMAGE: &str = "debian-13-genericcloud-amd64.qcow2";

#[derive(Debug, Serialize)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

pub fn run(home: &Path) -> Vec<Check> {
    let image = home.join(".cabin").join("downloads").join(DEBIAN_IMAGE);
    let qemu = find_qemu(home);
    let hypervisor = hypervisor_enabled();
    vec![
        Check {
            name: "qemu",
            ok: qemu.is_some(),
            detail: qemu.map_or("QEMU is not installed".into(), |p| p.display().to_string()),
        },
        Check {
            name: "hypervisor",
            ok: hypervisor,
            detail: if hypervisor {
                "Windows Hypervisor Platform is on".into()
            } else {
                "turn on Windows Hypervisor Platform in Windows features, then restart".into()
            },
        },
        Check {
            name: "debian-image",
            ok: image.is_file(),
            detail: image.display().to_string(),
        },
    ]
}

/// Prefers a copy in `.cabin/qemu`, then the normal install folder.
pub fn find_qemu(home: &Path) -> Option<PathBuf> {
    let installed = std::env::var_os("ProgramFiles").map(|p| PathBuf::from(p).join("qemu"));
    [Some(home.join(".cabin").join("qemu")), installed]
        .into_iter()
        .flatten()
        .map(|dir| dir.join(QEMU_EXE))
        .find(|exe| exe.is_file())
}

fn hypervisor_enabled() -> bool {
    // InstallState 1 means enabled. This query does not need admin rights.
    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(Get-CimInstance Win32_OptionalFeature -Filter \"Name='HypervisorPlatform'\").InstallState",
        ])
        .output()
        .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).trim() == "1")
}
