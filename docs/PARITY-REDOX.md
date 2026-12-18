# Redox OS AppVM compared with a Linux qube (Drop 2, `0.9.0-2`)

This table compares **Redox OS Drop 2 (`0.9.0-2`)** — both Desktop (`redox`) and Minimal (`redox-minimal`) templates across `HVM` and optional `PVH` modes — against a standard Linux AppVM on Qubes OS 4.3.

Note: Linux remains the reference qube for full POSIX tooling and desktop software. Redox OS Drop 2 targets Qubes guest integration parity in an AppVM without requiring any `dom0` changes for `HVM` (or with only the single signed `redox-pvh-2` loader package for `PVH`).

| Capability | Redox OS (Drop 2) | Linux qube | Notes |
|---|---|---|---|
| `HVM` boot (`virt_mode=hvm`, `kernel=''`) | yes | yes | Built-in Redox BIOS HVM bootloader (`f586775`); zero `dom0` changes needed; verified at `1024 MiB` (`12s`) and `400 MiB` (`9s`) |
| `PVH` boot (`virt_mode=pvh`, `kernel=redox-pvh-2`) | yes (optional) | yes | Uses signed `qubes-kernel-redox-pvh` (`29bc072`) or Track 2 loader tarball; zero stubdomain; verified live on both `redox` (`7s`) and `redox-minimal` (`12s`) with shared `/home` across HVM/PVH switches |
| Minimal base + Desktop variants | yes | yes | `qubes-template-redox` (Orbital desktop) and `qubes-template-redox-minimal` (CLI/console base) |
| Track 2 modular packages & source build | yes | yes | Signed `redox-qubes-packages-0.9.0-2.tar.gz` (`kernel`, `agents`, `gui`, `usb`, `pvh`) + source patches & RPM specs |
| Xen bus, grant tables, event channels | yes | yes | Rust kernel + Xen userland frontends (`xenbusd`, `xen-control`) |
| QubesDB & incoming `qrexec` (`qvm-run`, `VMExec`) | yes | yes | `root` and `user` execution + `qubes.VMExec` / `qubes.VMExecGUI` + `qubes.StartApp` |
| Outgoing `qrexec` & `qvm-copy` | yes | yes | Two-way `qvm-copy` between Redox and Linux qubes |
| Template + persistent `/home` private volume | yes | yes | Private disk (`xbd1`) persists `/home` across restarts and HVM <-> PVH mode switches |
| Block attach (`qvm-block` / `xen-blkfrontd`) | yes | yes | Functional in testing |
| Networking (`xen-netfrontd`, DNS, netvm switch) | yes | yes | Works behind `sys-firewall`; sustained bulk speed slower than Linux |
| Updates proxy (`127.0.0.1:8082`, `qubes-pkg`) | yes | yes | System packages protected in `/etc/pkg/packages.toml`; template upgrades via `qvm-template upgrade` |
| Time & timezone sync (`qubes-sync-time`) | yes | yes | Syncs at boot and every 6 hours from `dom0` |
| Memory balancing (`xen-balloon` / `meminfo-writer`) | yes | yes | Set `maxmem` above `memory` in `dom0` |
| GUI virtualization & clipboard (`orbital-qubes`) | yes | yes | `display.qubes` handoff (`early = false`), pre-bound `0600` provider socket, Orbital desktop (`redox`), clean console handoff (`redox-minimal`), `orbterm-qubes` signal/PTY fixes |
| Audio (`qubes-audio`) | yes | yes | Basic playback support |
| USB attach (`qvm-usb`, block & HID) | partial | yes | Experimental; Group A USB/xHCI/USB-IP concurrency fixes included, real-hardware testing with community devices welcome; no FAT driver in image |
| Network qube (`sys-net`/`sys-firewall`) & PCI passthrough | no | yes | Out of scope for Drop 2 AppVMs |
| POSIX shell & native GUI app ecosystem | partial | yes | `ion` default + `/usr/bin/bash`, `orbterm-qubes`, basic utilities; no browser/office suite, no `sed`/`awk`/`python3`/`perl` |
| Static concurrency & security review | partial | yes | Earlier reviews covered Group A USB, GUI and orbterm. Independent review of the release scripts was waived for Drop 2. No independent human audit. |
| Extended hardware soak | no (not run before Drop 2) | yes | Drop 2 verifies full dual-template HVM/PVH functional acceptance, but intentionally ships early without multi-run overnight soak suites |
