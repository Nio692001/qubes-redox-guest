# Redox OS guest templates and modular packages for Qubes OS 4.3 (Drop 3, `0.9.0-3`)

Status: **early experimental release, Qubes OS 4.3 only.** Not for daily use or production workloads yet.

This repository holds the guest sources, patches, RPM build recipes, dom0 repository configuration, and documentation for **Redox OS on Qubes OS 4.3 (Drop 3, tag `redox-drop3`)**, aligned with the unified two-track layout used by the BSD guests:

1. **Track 1 — Premade signed templates (`HVM` default + optional `PVH`) and `dom0` `PVH` kernel shim:**
   1a. **Desktop template (`qubes-template-redox-0.9.0-3.noarch.rpm`, template `redox`):** full Orbital desktop (`orbital`, `orbdata`, `orbterm`, `orbutils` + X/XML libraries), `orbital-qubes`, `orbterm-qubes`, `qubes-gui` HVM `display.qubes` handoff + pre-bound `0600` provider socket, Xen paravirtual disk/network/balloon/console/control frontends, `qrexec`, `qubesdb`, `qfile`, audio, time sync, and experimental Qubes USB import.
   1b. **Minimal base template (`qubes-template-redox-minimal-0.9.0-3.noarch.rpm`, template `redox-minimal`):** compact command-line base with the exact same Xen/Qubes agents, `qrexec`, `qubes-gui` console handoff, `orbterm-qubes`, and `qubes-pkg`, without the `38 MiB` Orbital package overlay.
   1c. **Optional `PVH` `dom0` kernel shim (`qubes-kernel-redox-pvh-29bc072-1.noarch.rpm` / `redox-pvh-2`):** Redox Paravirtualized Hardware (`PVH`) bootloader (`29bc072`) so any `redox` or `redox-minimal` template/AppVM can switch cleanly between Hardware-assisted Virtual Machine (`HVM`, default) and `PVH` (zero QEMU stubdomain) without changing the root disk. The loader is unchanged from Drop 2.
2. **Track 2 — Modular overlay bundle and advanced self-deployment (`redox-qubes-packages-0.9.0-3.tar.gz` + [docs/REDOX-GUIDE.md](docs/REDOX-GUIDE.md)):**
   2a. One OpenPGP-signed bundle containing five checksummed archives (`qubes-redox-kernel`, `qubes-redox-agents`, `qubes-redox-gui`, `qubes-redox-usb`, and `redox-pvh-loader`) with `install-overlay.sh`, plus full from-source patch rebuild instructions.

## Quick links

1. Install & upgrade steps (`dom0`, `HVM` + `PVH`): [docs/INSTALL-REDOX.md](docs/INSTALL-REDOX.md)
2. Track 2 from-source & modular deployment guide: [docs/REDOX-GUIDE.md](docs/REDOX-GUIDE.md)
3. Tester walkthrough and checks: [docs/TESTER-GUIDE-REDOX.md](docs/TESTER-GUIDE-REDOX.md)
4. Feature parity vs. a Linux qube: [docs/PARITY-REDOX.md](docs/PARITY-REDOX.md)
5. Provenance, licensing, and AI-authorship disclosure: [docs/PROVENANCE-REDOX.md](docs/PROVENANCE-REDOX.md)
6. Drop 3 (`0.9.0-3`) release notes: [docs/RELEASE-NOTES-DROP3.md](docs/RELEASE-NOTES-DROP3.md)
7. Drop 2 (`0.9.0-2`) release notes: [docs/RELEASE-NOTES-DROP2.md](docs/RELEASE-NOTES-DROP2.md)
8. Drop 1 (`0.9.0-1`) release notes: [docs/RELEASE-NOTES-DROP1.md](docs/RELEASE-NOTES-DROP1.md)
9. Community tester follow-up note: [docs/FORUM-REPLY-DROP2.md](docs/FORUM-REPLY-DROP2.md)
10. Drop 2 forum announcement draft: [docs/FORUM-POST-DROP2.md](docs/FORUM-POST-DROP2.md)
11. Release signing keys and fingerprints: [docs/keys.md](docs/keys.md)
12. `dom0` repository definition and public key: [dom0/qubes-redox-guest.repo](dom0/qubes-redox-guest.repo), [dom0/RPM-GPG-KEY-qubes-redox-guest](dom0/RPM-GPG-KEY-qubes-redox-guest)
13. Security vulnerability reporting: [SECURITY.md](SECURITY.md)
14. Contributing and upstream policy: [CONTRIBUTING.md](CONTRIBUTING.md)
15. RPM specs and build scripts: [rpm/](rpm/)
16. Scrubbed Xen/Qubes drivers, patches, root-image tools, and Track 2 installer: [redox/drivers/xen/](redox/drivers/xen/), [redox/kernel/](redox/kernel/), [redox/usb/](redox/usb/), [redox/orbterm/](redox/orbterm/), [redox/bootloader-pvh/](redox/bootloader-pvh/), [redox/tools/qubes-root-image/](redox/tools/qubes-root-image/), [redox/packages/](redox/packages/)
17. MIT license: [LICENSE](LICENSE)
18. Publication hygiene scan report: [SCAN-REPORT-REDOX.md](SCAN-REPORT-REDOX.md)

## Source revisions in Drop 3 (`0.9.0-3`)

| Component | Version / revision | Notes |
|---|---|---|
| Base userland, Xen/Qubes agents, `qubes-vmexec`, `qubes-update-agent` | `c78c8da76` | New in Drop 3 (was `f8ce40b5`). `qubes.PostInstall` runs as root so templates get their Qubes features; `qubes-update-agent` lets the Qubes updater work on Redox |
| `qubes-gui`, USB Group A | `f8ce40b5` (`f8ce40b5a67f918d25cc39bef5c46a514a5c6093`), USB `4e6caaca` | Unchanged from Drop 2. Group A USB/xHCI hardening plus `qubes-gui` HVM `display.qubes` handoff (`early = false`), pre-bound `0600` provider socket, and `/etc/qubes-rpc/qubes.StartApp` sync |
| Redox kernel (Xen HVM/PVH support) | `9592d2fa4` | New in Drop 3 (was `80e18e9f`). Xen grant tables, event channels, unmap notify, IRQ/APIC updates, plus a periodic local APIC tick under Xen when the CPU has no TSC-deadline timer |
| Root-image tools ([redox/tools/qubes-root-image/](redox/tools/qubes-root-image/)) | `2199a17eb` | New in Drop 3. Grow and check the template root image (5 GiB, 5120 MiB) |
| Qubes terminal (`orbterm-qubes`) | `e31ecbc4` (`e31ecbc4cdf8e69aced3044b7ba295776da7bd9f`) | Unchanged from Drop 2. Qubes clipboard/job-control plus `EINTR`, monotonic-timer child polling, non-blocking PTY write backpressure, and PTY setup/resize fixes |
| HVM BIOS bootloader | `f586775` (`7776bdcc`) | Embedded inside both template root images (`kernel=''` in `dom0`) |
| PVH `dom0` bootloader shim (`redox-pvh-2`) | `29bc072` (`1f4e44fb`) | Unchanged from Drop 2. Optional standalone `dom0` kernel RPM `qubes-kernel-redox-pvh-29bc072-1.noarch.rpm` and Track 2 `redox-pvh-loader-29bc072.tar` (`vmlinuz` `221,112` B + `initramfs` `4,096` zero bytes) |
| Templates | `0.9.0-3` | `qubes-template-redox-0.9.0-3.noarch.rpm` (desktop with Orbital) and `qubes-template-redox-minimal-0.9.0-3.noarch.rpm` (minimal base); 5 GiB (5120 MiB) root disk with about 4.8 GiB free |

## Honest scope and limitations

Redox OS is a microkernel operating system written in Rust with a small native userland. Treat Drop 3 as an interactive OS/Xen parity preview rather than a drop-in Linux desktop:

1. **AppVM role only:** Not intended for `sys-net`, `sys-firewall`, or PCI passthrough (`sys-usb`).
2. **Small app & shell userland:** `redox` ships Orbital + `orbterm-qubes` + core utilities, not a web browser or office suite. Default shell is `ion` (`/usr/bin/bash` is also included); `sed`, `awk`, `python3`, and `perl` are absent, and Redox `grep` lacks `-a`, `-E`, and `-e`.
3. **Experimental USB & early preview scope:** `qvm-usb` mass storage and HID include Group A concurrency/spec hardening, and community hardware testing is welcome. No FAT filesystem driver is present for USB flash drives. Sustained bulk network throughput lags a Linux qube, and an intermittent `ls /scheme` hang (~1 in 150 calls) remains open.
4. **Updates through the Qubes updater:** `qubes-update-agent` updates only apps you installed from a package repository. System parts (kernel, base) and this fork's `orbital` and `orbterm` update only with a new template (`qvm-template upgrade`). Templates installed from Drop 1 or Drop 2 very likely lack their Qubes features; installing Drop 3 fixes it, and after an in-place upgrade run `qvm-run -u root --service <template> qubes.PostInstall` once in `dom0`.

## Provenance and disclaimer

Code added to this Redox fork is MIT-licensed and was written largely by AI coding assistants (mainly Claude, with Google Antigravity in the last days before Drop 2; OpenAI Codex reviewed but did not write the fork's code) under the owner's direction, architecture selection, and review. Because Redox OS does not accept LLM-generated contributions upstream, none of this fork is submitted upstream to Redox. See [docs/PROVENANCE-REDOX.md](docs/PROVENANCE-REDOX.md) for the tools, models and settings, how complete the development record is, and two worked examples taken from the session records.

This is an independent community research project. It is not part of, or endorsed by, the Qubes OS or Redox OS projects.
