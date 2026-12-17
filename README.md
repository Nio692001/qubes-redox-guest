# Redox OS guest template for Qubes OS 4.3 (Tester Drop 1, `0.9.0-1`)

Status: **early experimental release, Qubes OS 4.3 only.** Not for daily use or production workloads yet.

This repository holds the guest sources, patches, RPM build recipe, dom0 repository configuration, and documentation for the **Redox OS Desktop Application Qube (AppVM) template** (`qubes-template-redox`, `0.9.0-1`) for Qubes OS 4.3. It ships intentionally early as a first-preview template package **without waiting for multi-run hardware soak testing**, reflecting Redox OS's earlier maturity compared to the BSD templates. It ships as a single Hardware-assisted Virtual Machine (HVM) template package with built-in Qubes agents, Orbital GUI integration, Xen paravirtual disk and network frontends, audio virtualization, time sync, memory balancing, and experimental Qubes USB import support. No dom0 code changes are required beyond adding the signed template repository.

## Quick links

1. Install steps (dom0): [docs/INSTALL-REDOX.md](docs/INSTALL-REDOX.md)
2. Tester walkthrough and checks: [docs/TESTER-GUIDE-REDOX.md](docs/TESTER-GUIDE-REDOX.md)
3. Feature parity vs. a Linux qube: [docs/PARITY-REDOX.md](docs/PARITY-REDOX.md)
4. Provenance, licensing, and AI-authorship disclosure: [docs/PROVENANCE-REDOX.md](docs/PROVENANCE-REDOX.md)
5. Drop 1 RC1 build artifacts and gate status: [docs/RELEASE-NOTES-DROP1.md](docs/RELEASE-NOTES-DROP1.md)
6. Draft announcement for the Qubes forum: [docs/FORUM-POST-DROP1.md](docs/FORUM-POST-DROP1.md)
7. Release signing keys and fingerprints: [docs/keys.md](docs/keys.md)
8. Domain zero (`dom0`) repository definition and public key: [dom0/qubes-redox-guest.repo](dom0/qubes-redox-guest.repo), [dom0/RPM-GPG-KEY-qubes-redox-guest](dom0/RPM-GPG-KEY-qubes-redox-guest)
9. Security vulnerability reporting: [SECURITY.md](SECURITY.md)
10. Contributing and upstream policy: [CONTRIBUTING.md](CONTRIBUTING.md)
11. Template RPM build recipe: [rpm/](rpm/)
12. Scrubbed Xen/Qubes drivers and patches: [redox/drivers/xen/](redox/drivers/xen/), [redox/kernel/redox-xen-hvm.patch](redox/kernel/redox-xen-hvm.patch), [redox/usb/redox-usb-group-a.patch](redox/usb/redox-usb-group-a.patch)
13. MIT license: [LICENSE](LICENSE)
14. Publication hygiene scan report: [SCAN-REPORT-REDOX.md](SCAN-REPORT-REDOX.md)

## What is in Drop 1 (`0.9.0-1`)

| Component | Version / revision | Notes |
|---|---|---|
| Base userland & Xen/Qubes drivers | `4e6caaca` (`4e6caaca46e268cc4e8162e18dcbb2d99b16b5c4`) | Includes Group A xHCI, USB hub/HID/storage, and Qubes USB import fixes |
| Redox kernel (Xen HVM support) | `80e18e9f` (`80e18e9f36bd3bb08a61f1e4e4f32e07c24dce68`) | Xen grant tables, event channels, unmap notify, IRQ/APIC updates |
| Bootloader (HVM BIOS) | `f586775` (`7776bdcc`) | Self-contained inside template root image (`kernel=''` in dom0) |
| Virtualization mode | HVM (`virt_mode=hvm`) | Template recipe: `qubes-template-redox-0.9.0-1.noarch.rpm` |
| Desktop environment | Orbital (`orbital-qubes`, `orbterm-qubes`) | Menu entry `redox-orbterm.desktop`, clipboard, 6 keyboard layouts |

## Honest scope and limitations

Redox OS is a microkernel operating system written in Rust with a small native userland. Treat Drop 1 as an interactive OS/Xen parity preview rather than a drop-in Linux desktop:

1. **Desktop AppVM role only:** Not intended for `sys-net`, `sys-firewall`, or PCI passthrough (`sys-usb`).
2. **HVM only in Drop 1:** PVH boot needs a dom0 boot shim that is not part of this drop.
3. **Small app & shell userland:** Ships Orbital + `orbterm-qubes` and core Redox utilities, not a browser or office suite. Default shell is `ion` (`/usr/bin/bash` is also included); `sed`, `awk`, `python3`, and `perl` are absent.
4. **Experimental USB & early preview scope:** `qvm-usb` mass storage and HID work experimentally (Group A hardening included; community testing on real USB devices is welcome). Drop 1 does not wait for multi-run hardware soak runs before initial community testing. No FAT filesystem driver is present for USB flash drives. An intermittent `ls /scheme` hang (~1 in 150 calls) remains open.

## Source snapshot in `redox/`

| Path | Contents |
|---|---|
| `redox/drivers/xen/` | Scrubbed production sources for the 14 Xen frontend and Qubes guest agent crates (`xenbusd`, `xen-blkfrontd`, `xen-netfrontd`, `xen-consoled`, `xen-control`, `xen-balloon`, `xen-vchan`, `qrexec-agent`, `qfile`, `qubesdb-agent`, `qubes-gui`, `qubes-audio`, `qubes-usb`, `qubes-private`) |
| `redox/kernel/` | Unified Xen HVM kernel diff (`redox-xen-hvm.patch`, base `73e92b4a7` -> target `80e18e9f3`) and apply instructions |
| `redox/usb/` | Unified USB / xHCI / hub / HID / storage Group A patch (`redox-usb-group-a.patch`, base `8ad1aefd3` -> target `4e6caaca`) and apply instructions |

## Provenance and disclaimer

Code added to this Redox fork is MIT-licensed and was written largely by AI coding assistants (Claude, Codex, and Gemini / Antigravity) under the owner's direction, architecture selection, and review. Because Redox OS does not accept LLM-generated contributions upstream, none of this fork is submitted upstream to Redox. See [docs/PROVENANCE-REDOX.md](docs/PROVENANCE-REDOX.md).

This is an independent community research project. It is not part of, or endorsed by, the Qubes OS or Redox OS projects.
