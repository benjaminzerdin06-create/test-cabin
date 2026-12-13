# Test Cabin

A lightweight Linux VM on a Windows PC where Claude can launch and test apps
with a virtual mouse and keyboard, without touching the PC's real input.

## Commands

| Command | What it does |
| --- | --- |
| `cabin doctor` | Checks that QEMU, the hypervisor and the Debian image are ready |
| `cabin apps` | Lists the apps and the RAM the VM gets for each |
| `cabin setup` | Builds the Debian VM from the downloaded image. Needed once |
| `cabin up --app juxable` | Starts the VM with the RAM that app needs, or use `--ram 512` |
| `cabin down` | Shuts the VM down, or every VM with `--all` |
| `cabin vms` | Lists the running VMs with their RAM and private address |
| `cabin reset` | Throws away every change since setup |
| `cabin status` | Shows whether the VM is running and the RAM in use |
| `cabin network off` | Unplugs the VM's internet, or `on` to plug it back in |
| `cabin snapshot save NAME` | Saves the VM's disk; also `list`, `restore` and `delete` |
| `cabin test start NAME`, `check`, `finish` | Records a test and writes a report with screenshots |
| `cabin exec "free -h"` | Runs a command inside the VM |
| `cabin build juxable` | Builds an app inside the VM, which must be off |
| `cabin open juxable` | Copies the built app into the running VM and starts it |
| `cabin launch NAME "COMMAND"` | Starts an app on the VM's screen |
| `cabin ps`, `logs NAME`, `kill NAME` | Shows, reads or stops launched apps |
| `cabin windows` | Lists the open windows and their positions |
| `cabin screenshot FILE.png` | Saves the VM's screen |
| `cabin click X Y`, `move`, `drag`, `scroll` | Uses the virtual mouse |
| `cabin type "TEXT"`, `cabin key ctrl+s` | Uses the virtual keyboard |

Add `--json` to any command for output a script can read. Settings are in
`cabin.toml`.

## Several VMs

Add `--vm NAME` to any command to use another VM, like
`cabin up --vm client --app juxable`. Each VM has its own disk on the same
Debian base. Every running VM is on a private network, 10.0.0.0/24, with the
main VM at 10.0.0.1 and the others numbered from .2. That network only links
the VMs to each other: a small switch inside Test Cabin passes packets between
them on 127.0.0.1 and stops when the last VM does.

## Window

`target\release\test-cabin.exe` shows the VM's live screen, what Claude is
doing, test results, snapshots and settings. **STOP CLAUDE** blocks Claude's
next commands until you press Resume. **Take over** lets you use the VM
yourself. The picker at the top left switches between VMs, and can add a new
one. Closing the window turns every VM off, even if Claude is using it.

## How isolated is it?

The VM cannot see the PC's files, and its window-less screen never receives the
PC's mouse or keyboard. While its internet link is on, programs in the VM can
still reach the local network and servers running on this PC.

## Development

```powershell
cargo test --workspace
```

Every change goes through a pull request with passing CI, and is merged only
after the owner approves it.
