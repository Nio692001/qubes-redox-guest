# Redox OS AppVM compared with a Linux qube (Drop 3, `0.9.0-3`)

This table compares **Redox OS Drop 3 (`0.9.0-3`)** — both Desktop (`redox`) and Minimal (`redox-minimal`) templates across `HVM` and optional `PVH` modes — against a standard Linux AppVM on Qubes OS 4.3.

Note: Linux remains the reference qube for full POSIX tooling and desktop software. Redox OS Drop 3 targets Qubes guest integration parity in an AppVM without requiring any `dom0` changes for `HVM` (or with only the single signed `redox-pvh-2` loader package for `PVH`).

| Capability | Redox OS (Drop 3) | Linux qube | Notes |
|---|---|---|---|
| `HVM` boot (`virt_mode=hvm`, `kernel=''`) | yes | yes | Built-in Redox BIOS HVM bootloader (`f586775`); zero `dom0` changes needed; verified in the Drop 3 rehearsal (desktop at `1024 MiB` and `400 MiB`, minimal) |
| `PVH` boot (`virt_mode=pvh`, `kernel=redox-pvh-2`) | yes (optional) | yes | Uses signed `qubes-kernel-redox-pvh` (`29bc072`) or Track 2 loader tarball; zero stubdomain; verified on both `redox` and `redox-minimal` in the Drop 3 rehearsal, with shared `/home` across HVM/PVH switches; periodic local APIC tick when the CPU has no TSC-deadline timer (tested on Intel with TSC-deadline forced off; AMD untested) |
| Minimal base + Desktop variants | yes | yes | `qubes-template-redox` (Orbital desktop) and `qubes-template-redox-minimal` (CLI/console base) |
| Track 2 modular packages & source build | yes | yes | Signed `redox-qubes-packages-0.9.0-3.tar.gz` (`kernel`, `agents`, `gui`, `usb`, `pvh`) + source patches & RPM specs |
| Xen bus, grant tables, event channels | yes | yes | Rust kernel + Xen userland frontends (`xenbusd`, `xen-control`) |
| QubesDB & incoming `qrexec` (`qvm-run`, `VMExec`) | yes | yes | `root` and `user` execution + `qubes.VMExec` / `qubes.VMExecGUI` + `qubes.StartApp` |
| Outgoing `qrexec` & `qvm-copy` | yes | yes | Two-way `qvm-copy` between Redox and Linux qubes |
| Template + persistent `/home` private volume | yes | yes | Private disk (`xbd1`) persists `/home` across restarts and HVM <-> PVH mode switches; 5 GiB (5120 MiB) template root disk with about 4.8 GiB free |
| Block attach (`qvm-block` / `xen-blkfrontd`) | yes | yes | Functional in testing |
| Networking (`xen-netfrontd`, DNS, netvm switch) | yes | yes | Works behind `sys-firewall`; sustained bulk speed slower than Linux |
| Updates proxy (`127.0.0.1:8082`, `qubes-pkg`) | yes | yes | System packages protected in `/etc/pkg/packages.toml`; template upgrades via `qvm-template upgrade` |
| Qubes updater (`qubes-vm-update`) | partial | yes | `qubes-update-agent` updates only apps installed from a package repository; the kernel, base, `orbital` and `orbterm` update only with a new template. The "nothing to update" path is tested end to end; updating an installed app is untested |
| Time & timezone sync (`qubes-sync-time`) | yes | yes | Syncs at boot and every 6 hours from `dom0` |
| Memory balancing (`xen-balloon` / `meminfo-writer`) | yes | yes | Set `maxmem` above `memory` in `dom0` |
| GUI virtualization & clipboard (`orbital-qubes`) | yes | yes | `display.qubes` handoff (`early = false`), pre-bound `0600` provider socket, Orbital desktop (`redox`), clean console handoff (`redox-minimal`), `orbterm-qubes` signal/PTY fixes |
| Audio (`qubes-audio`) | yes | yes | Basic playback support |
| USB attach (`qvm-usb`, block & HID) | partial | yes | Experimental; Group A USB/xHCI/USB-IP concurrency fixes included, real-hardware testing with community devices welcome; no FAT driver in image |
| Network qube (`sys-net`/`sys-firewall`) & PCI passthrough | no | yes | Out of scope (AppVM role only) |
| POSIX shell & native GUI app ecosystem | partial | yes | `ion` default + `/usr/bin/bash`, `orbterm-qubes`, basic utilities; no browser/office suite, no `sed`/`awk`/`python3`/`perl` |
| Static concurrency & security review | partial | yes | Earlier reviews covered Group A USB, GUI and orbterm. Independent review of the release scripts was waived for Drop 2. Drop 3 changes were reviewed by Codex, Claude and Gemini, with fuzzing; some final changes were not re-checked by every reviewer (see [RELEASE-NOTES-DROP3.md](RELEASE-NOTES-DROP3.md)). No independent human audit. |
| Extended hardware soak | no | yes | Drop 3 verification is a full rehearsal on the final RPMs (both templates, HVM and PVH) plus unit tests, without multi-run overnight soak suites |
