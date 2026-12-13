# Testing apps with Test Cabin

Use `target\release\cabin.exe` (build it with `cargo build --release`). It runs
apps in a Linux VM with a virtual mouse and keyboard. Add `--json` for
machine-readable output. Commands and settings: [README.md](README.md) and
[cabin.toml](cabin.toml).

A typical test:

```bash
cabin build juxable          # only after the source changed; the VM must be off
cabin reset                  # start from a clean system
cabin up --app juxable       # RAM comes from cabin.toml
cabin open juxable
cabin windows                # wait until the app's window is listed
cabin screenshot shot.png    # look, then act on what you see
cabin click 617 390
cabin type "hello"; cabin key enter
cabin logs juxable; cabin ps # errors and exit codes
cabin down                   # gives the RAM back
```

- To leave a report for the owner, run `cabin test start NAME` first, then
  `cabin test check "Play makes no error"` (add `--fail` if it went wrong) after
  each thing you verify, and `cabin test finish` at the end.
- Coordinates are screenshot pixels. Take a new screenshot after each step that
  changes the screen.
- You have root in the VM: `cabin exec "sudo apt-get install -y PACKAGE"`.
  `cabin reset` undoes everything.
- If a command says the owner paused Claude, stop and tell them. Never remove
  the pause yourself.
- Windows-only bugs do not show up here.
- Never put passwords, keys or logins in the VM.

## Several VMs and a private network

Add `--vm NAME` to any command to use another VM; without it you use the main
VM. A new name creates a fresh VM on its first `up`. All running VMs share a
private network that reaches nothing else: the main VM is always `10.0.0.1`,
the others get `10.0.0.2`, `.3` and so on (`cabin vms` lists them). Use it to
test two apps talking over a LAN:

```bash
cabin up --vm host --app cutwish     # prints its address, e.g. 10.0.0.2
cabin up --vm client --app cutwish   # e.g. 10.0.0.3
cabin --vm host open cutwish
cabin --vm client open cutwish
cabin --vm client exec "ping -c1 10.0.0.2"
cabin --vm client screenshot client.png
cabin vms                            # names, RAM and addresses
cabin down --all
```

- Each VM needs its own RAM, so check the PC has room for both.
- `cabin build` always runs on the main VM; every VM can `open` the result.
- Snapshots are shared: save one from a VM and restore it into another.
- The owner can watch any VM by picking it in the window.

# Changing Test Cabin

Work on a branch and open a pull request. Run `cargo fmt --all`,
`cargo clippy --workspace --all-targets -- -D warnings` and
`cargo test --workspace` first. Before every merge, tell the owner briefly what
it contains, why, and how it helps the tool, then wait for their OK.
