# Redox OS AppVM compared with a Linux qube (Drop 1)

This table compares the **Redox OS Drop 1 HVM Desktop AppVM template** (`0.9.0-1`) against a standard Linux AppVM on Qubes OS 4.3.

Note: Linux remains the reference qube for full POSIX tooling and desktop software. Redox OS Drop 1 targets Qubes guest integration parity in a self-contained HVM Desktop AppVM without requiring any dom0 modifications.

| Capability | Redox OS (Drop 1) | Linux qube | Notes |
|---|---|---|---|
| HVM boot (`virt_mode=hvm`, `kernel=''`) | yes | yes | Built-in Redox BIOS HVM bootloader (`f586775`); no dom0 changes needed |
| PVH boot | no | yes | Deferred from Drop 1 (PVH requires a separate dom0 boot shim) |
| Xen bus, grant tables, event channels | yes | yes | Rust kernel + Xen userland frontends (`xenbusd`, `xen-control`) |
| QubesDB & incoming `qrexec` (`qvm-run`, `VMExec`) | yes | yes | `root` and `user` execution + `qubes.VMExec` / `qubes.VMExecGUI` |
| Outgoing `qrexec` & `qvm-copy` | yes | yes | Two-way `qvm-copy` between Redox and Linux qubes |
| Template + persistent `/home` private volume | yes | yes | Private disk (`xbd1`) persists `/home` across restarts |
| Block attach (`qvm-block` / `xen-blkfrontd`) | yes | yes | Functional in testing |
| Networking (`xen-netfrontd`, DNS, netvm switch) | yes | yes | Works behind `sys-firewall`; sustained bulk speed slower than Linux |
| Updates proxy (`127.0.0.1:8082`, `qubes-pkg`) | yes | yes | Template upgrades use `qvm-template upgrade redox` |
| Time & timezone sync (`qubes-sync-time`) | yes | yes | Syncs at boot and every 6 hours from dom0 |
| Memory balancing (`xen-balloon` / `meminfo-writer`) | yes | yes | Set `maxmem` above `memory` in dom0 |
| GUI virtualization & clipboard (`orbital-qubes`) | yes | yes | `orbterm-qubes`, menu item `redox-orbterm.desktop`, 6 keyboard layouts |
| Audio (`qubes-audio`) | yes | yes | Basic playback support |
| USB attach (`qvm-usb`, block & HID) | partial | yes | Experimental; Group A USB/xHCI/USB-IP concurrency fixes included, real-hardware testing with community devices welcome; no FAT driver in image |
| Network qube (`sys-net`/`sys-firewall`) & PCI passthrough | no | yes | Out of scope for Drop 1 Desktop AppVM |
| POSIX shell & native GUI app ecosystem | partial | yes | `ion` default + `/usr/bin/bash`, `orbterm-qubes`, basic utilities; no browser/office suite, no `sed`/`awk`/`python3`/`perl` |
| Static concurrency & security review | partial | yes | AI-assisted multi-pass review completed (Group A approved); independent third-party audit pending |
| Extended hardware soak | no (not run before Drop 1) | yes | Drop 1 intentionally ships without multi-run soak testing; Redox OS is earlier-stage than the BSD guests, with community testing and later soaks to follow |
