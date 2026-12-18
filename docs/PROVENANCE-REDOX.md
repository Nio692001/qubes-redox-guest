# Provenance and licensing: Redox OS guest fork for Qubes OS 4.3 (Drop 2)

## 1. Scope

This document describes authorship, licensing, and source provenance for the Xen and Qubes OS guest additions in this Redox OS Drop 2 (`0.9.0-2`) release:

1. Userspace Xen frontends and Qubes agents (`xenbusd`, `xen-blkfrontd`, `xen-netfrontd`, `xen-consoled`, `xen-control`, `xen-balloon`, `xen-vchan`, `qrexec-agent`, `qfile`, `qubesdb-agent`, `qubes-gui`, `qubes-audio`, `qubes-usb`, `qubes-private`, `qubes-pkg` updates proxy support).
2. Redox kernel additions for Xen `HVM` and `PVH` guests (grant tables, event channels, unmap notifications, IRQ/APIC helpers).
3. Bootloader updates: `HVM` BIOS (`f586775`) and `PVH` `dom0` kernel shim (`29bc072`), plus Orbital Qubes window/clipboard/keymap integration and `orbterm-qubes` signal/PTY reliability fixes (`e31ecbc4`).
4. USB / xHCI host, hub, mass-storage, HID, and Qubes USB import hardening (Group A).
5. Drop 2 packaging recipes (`rpm/`) and Track 2 modular overlay installer (`install-overlay.sh`).

## 2. Authorship

1. **AI-assisted implementation:** The new code and modifications in this Qubes/Xen Redox guest fork were written by AI coding assistants — **Claude (Anthropic)**, **Codex (OpenAI)**, and **Gemini / Antigravity (Google)** — working iteratively under the project owner's supervision.
2. **Human direction and ownership:** The project owner set goals, architectural boundaries, and security requirements, chose what commits to accept, operated build/verification environments, and performed final publication decisions.
3. **Copyright note:** Under U.S. Copyright Office guidance (2025), copyright protection requires human authorship; code generated largely by AI systems may lack individual human copyright outside human selection, arrangement, and review. This notice records those facts transparently so downstream users and reviewers have an accurate record.

## 3. Protocol sources and clean-room boundaries

1. **Redox OS (MIT License):** Upstream OS codebase, drivers, Orbital display server, and bootloader served as the baseline.
2. **Qubes OS specifications (`core-qrexec`, `core-qubesdb`, `gui-agent-linux`, `core-agent-linux`, `core-vchan-xen`, `app-linux-usb-proxy`):** Consulted as wire-protocol and service specifications (vchan ports, message framing, feature names, service conventions). No Qubes GPL/Python/C source files were copied into Redox Xen/Qubes crates; protocol behavior was implemented from scratch in Rust and noted in source comments where relevant.
3. **Linux & USB/xHCI specifications:** Xen public headers/protocol specs (grant tables, event channels, XenStore, `vbd`, `netif`), USB 2.0 / 3.2, xHCI 1.2b, HID 1.11, and Linux USB/Xen protocol behavior were referenced as specifications and verified by marker checks (no GPL or third-party copyright headers copied into added Rust source). Note that marker checks establish clean boundaries at source/header level rather than a line-by-line similarity audit against external repositories.

## 4. License

1. Upstream Redox OS files and upstream Orbital packages retain their existing MIT / permissive attributions.
2. New guest agents, drivers, kernel/bootloader additions, Orbital Qubes mode, and Drop 2 packaging recipes created for this project are licensed under the **MIT License**, matching Redox OS.

## 5. Verification status

1. **Static & host unit testing:** Drop 2 includes `294` host unit tests across the modified Rust crates (`277` Group A USB/xHCI/USB-IP tests, `7` `qubes-gui` handoff/socket/fallback tests, and `10` `orbterm` `EINTR`/monotonic-timer/non-blocking PTY write tests), offline shell pipeline negative/positive tests, clean `x86_64-unknown-redox` cross-compiles, and independent cross-provider static/concurrency review.
2. **Independent human security audit:** Not yet performed.
3. **Live hardware verification:** Drop 2 passed live Qubes OS 4.3 hardware verification across both `qubes-template-redox` and `qubes-template-redox-minimal` in both `HVM` (`1024 MiB` and `400 MiB`) and `PVH` (`redox-pvh-2`), verifying live Orbital + `orbterm-qubes` lifecycle, console-only handoff, `0600` provider socket permissions, `/home` cross-mode persistence, and Track 2 bundle extraction. Multi-run overnight hardware soak suites are deferred to follow-up work.

## 6. Upstream contribution policy

Upstream Redox OS does not accept LLM-generated contributions (`CONTRIBUTING.md`). Accordingly, none of the AI-generated guest additions in this fork are offered upstream to Redox OS, and any public release carries this provenance notice.
