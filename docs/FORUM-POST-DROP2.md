# Redox OS guest templates and modular packages for Qubes OS 4.3 — Drop 2 (`0.9.0-2`)

Following feedback on Drop 1 (`0.9.0-1`), **Redox OS Drop 2 (`0.9.0-2`, tag `redox-drop2`)** fixes the Drop 1 Hardware-assisted Virtual Machine (`HVM`) Orbital display/terminal bug and brings Redox OS into the same **two-track layout** as the FreeBSD, OpenBSD, and OPNsense releases:

1. **Track 1A — Desktop template (`qubes-template-redox` `0.9.0-2`, dual `HVM` + `PVH`):**
   1a. Includes upstream `orbital`, `orbdata`, `orbterm`, `orbutils` (plus dependencies) directly in the image so `orbterm-qubes` and Qubes appmenus work out of the box.
   1b. Fixes `qubes-gui` `HVM` framebuffer handoff (`early = false`), pre-binds `/var/run/qubes/qubes-gui` securely (`0600`) before `daemon.ready()`, syncs `/etc/qubes-rpc/qubes.StartApp`, and fixes `orbterm-qubes` `EINTR` / monotonic child-exit polling / non-blocking PTY write issues.
2. **Track 1B — Minimal base template (`qubes-template-redox-minimal` `0.9.0-2`, dual `HVM` + `PVH`):**
   2a. Compact command-line base (`296 MiB` free on `/`) with all Xen/Qubes agents, immediate `qubes-gui` console handoff, and `qubes-pkg`, without the Orbital desktop overlay.
3. **Track 1C — Optional `PVH` `dom0` kernel shim (`qubes-kernel-redox-pvh-29bc072-1.noarch.rpm` / `redox-pvh-2`):**
   3a. Installs `/var/lib/qubes/vm-kernels/redox-pvh-2/{vmlinuz,initramfs}` so either `redox` or `redox-minimal` can switch cleanly between `HVM` (default, zero `dom0` changes) and `PVH` (zero QEMU stubdomain) on the exact same root disk and persistent `/home` volume.
4. **Track 2 — Modular overlay bundle & source build guide (`redox-qubes-packages-0.9.0-2.tar.gz` + `docs/REDOX-GUIDE.md`):**
   4a. One OpenPGP-signed bundle of component tarballs (`kernel`, `agents`, `gui`, `usb`, `pvh`) with SHA-256 verification and `install-overlay.sh`, plus full source patches (`redox/`) and RPM build scripts (`rpm/`).

### Verification highlights before release

1. Passed `294` Rust host unit tests + clean `x86_64-unknown-redox` cross-builds with earlier independent review of USB, GUI and terminal changes.
2. Passed live Qubes OS 4.3 hardware verification across **both templates** and **both `HVM` and `PVH` modes** (`1024 MiB` and `400 MiB` HVM on desktop, `7s` PVH boot on desktop, console handoff + PVH on minimal, `srw-------` socket, live `orbital-qubes` + `orbterm-qubes` + clean `SIGTERM` exit with `0` panics, and cross-mode `/home` persistence).

*(Honest scope reminder: Redox OS remains an early-stage experimental AppVM preview — no `sys-net`/`sys-firewall`/`sys-usb` roles, small native app userland without browsers/Python/awk/sed or FAT32 USB drivers, slower bulk networking than Linux, open intermittent `ls /scheme` ~1-in-150 hang, and AI-assisted new code disclosed transparently in `docs/PROVENANCE-REDOX.md`.)*

### Install or upgrade in `dom0`

Repository URL: `https://nio692001.github.io/qubes-redox-guest/` | Release & assets: `https://github.com/Nio692001/qubes-redox-guest/releases/tag/redox-drop2`

    qvm-template upgrade --enablerepo=qubes-redox-guest redox
    qvm-template install --enablerepo=qubes-redox-guest redox-minimal

See `docs/INSTALL-REDOX.md` for first-time repo/key fingerprint setup (`68A2907FEDF3499F11AC01172B878FCC2AE93423`) and optional `PVH` setup, and `docs/REDOX-GUIDE.md` for Track 2 modular overlays and source rebuilds.
