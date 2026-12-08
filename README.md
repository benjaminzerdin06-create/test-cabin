# Test Cabin

A lightweight Linux VM on a Windows PC where Claude can launch and test apps
with a virtual mouse and keyboard, without touching the PC's real input.

## Commands

| Command | What it does |
| --- | --- |
| `cabin doctor` | Checks that QEMU, the hypervisor and the Debian image are ready |
| `cabin apps` | Lists the apps and the RAM the VM gets for each |

Add `--json` to any command for output a script can read. Settings are in
`cabin.toml`.

## Development

```powershell
cargo test --workspace
```

Every change goes through a pull request with passing CI, and is merged only
after the owner approves it.
