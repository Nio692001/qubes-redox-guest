Thanks again for testing `0.9.0-1` right away and sharing the exact `orbterm-qubes` traceback (`terminal: failed to get display size: "No such device (os error 19)"`). Rather than pushing a minimal patch alone, we combined those fixes with the full dual-template + optional `PVH` work into **Drop 2 (`0.9.0-2`, tag `redox-drop2`)**:

1. **Desktop Orbital environment & `orbterm-qubes` fixes (`qubes-template-redox` `0.9.0-2`):**
   1a. Baked all nine required upstream non-system Orbital packages (`orbital`, `orbdata`, `orbterm`, `orbutils` + X11/XKB/XML libraries) directly into the template image so `/usr/share/ui/orbital.toml`, Fira Sans/Mono fonts, and icons are present out of the box.
   1b. Changed `qubes-gui` `display.qubes` registration from `early = true` to `early = false` so `inputd` cleanly hands off from the `vesad` boot framebuffer in HVM mode instead of showing an unclosable blank screen, and pre-bound `/var/run/qubes/qubes-gui` with root-only `0600` permissions before `daemon.ready()` so `orbital-qubes` connects reliably. Also synced `/etc/qubes-rpc/qubes.StartApp` with `/usr/bin/qubes-startapp`.
   1c. Fixed `EINTR` (Interrupted system call) panics in `orbterm-qubes` across event queue waits, PTY setup/`TIOCSWINSZ`, monotonic-timer child polling, and non-blocking PTY writes (`0` panics on `SIGTERM` exit in live testing).
2. **Added Minimal base template (`redox-minimal` `0.9.0-2`), optional `PVH` mode, and Track 2 modular packages:**
   2a. **Minimal base (`qubes-template-redox-minimal-0.9.0-2`):** compact command-line base with Xen/Qubes agents, immediate console GUI window handoff, and `qubes-pkg` without the `38 MiB` Orbital overlay.
   2b. **Optional `PVH` (`qubes-kernel-redox-pvh-29bc072-1.noarch.rpm` / `redox-pvh-2`):** same template disk image boots in either `HVM` (`kernel=''`, default) or zero-stubdomain `PVH` (`virt_mode=pvh`, `kernel=redox-pvh-2`), with persistent `/home` shared across mode switches.
   2c. **Track 2 (`redox-qubes-packages-0.9.0-2.tar.gz` + `docs/REDOX-GUIDE.md`):** a signed bundle of modular component tarballs plus from-source build instructions.

All live checks on Qubes OS 4.3 passed across both `redox` (`HVM` at `1024` and `400` MiB + `PVH`) and `redox-minimal` (`HVM` + `PVH`), including live Orbital + `orbterm-qubes` launch and clean `SIGTERM` exit.

Once `0.9.0-2` is live in the repo, upgrade in `dom0` (with Redox qubes shut down):

    qvm-template upgrade --enablerepo=qubes-redox-guest redox

*(Or if `qvm-template` prefers a clean replace on your setup: `qvm-template remove redox && qvm-template install --enablerepo=qubes-redox-guest redox`, then re-apply `memory=1024`, `maxmem=2048`, `vcpus=2`, `qrexec_timeout=300`.)*
