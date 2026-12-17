# Provenance and licensing: Redox OS guest fork for Qubes OS 4.3 (Drop 1)

## 1. Scope

This document describes authorship, licensing, and source provenance for the Xen and Qubes OS guest additions in this Redox OS Drop 1 fork:

1. Userspace Xen frontends and Qubes agents (`xenbusd`, `xen-blkfrontd`, `xen-netfrontd`, `xen-consoled`, `xen-control`, `xen-balloon`, `xen-vchan`, `qrexec-agent`, `qfile`, `qubesdb-agent`, `qubes-gui`, `qubes-audio`, `qubes-usb`, `qubes-private`, `qubes-pkg` updates proxy support).
2. Redox kernel additions for Xen HVM guests (grant tables, event channels, unmap notifications, IRQ/APIC helpers).
3. Bootloader HVM BIOS updates and Orbital Qubes window/clipboard/keymap integration.
4. USB / xHCI host, hub, mass-storage, HID, and Qubes USB import hardening (Group A).

## 2. Authorship

1. **AI-assisted implementation:** The new code and modifications in this Qubes/Xen Redox guest fork were written by AI coding assistants — **Claude (Anthropic)**, **Codex (OpenAI)**, and **Gemini / Antigravity (Google)** — working iteratively under the project owner's supervision.
2. **Human direction and ownership:** The project owner set goals, architectural boundaries, and security requirements, chose what commits to accept, operated build/verification environments, and performed final publication decisions.
3. **Copyright note:** Under U.S. Copyright Office guidance (2025), copyright protection requires human authorship; code generated largely by AI systems may lack individual human copyright outside human selection, arrangement, and review. This notice records those facts transparently so downstream users and reviewers have an accurate record.

## 3. Protocol sources and clean-room boundaries

1. **Redox OS (MIT License):** Upstream OS codebase, drivers, Orbital display server, and bootloader served as the baseline.
2. **Qubes OS specifications (`core-qrexec`, `core-qubesdb`, `gui-agent-linux`, `core-agent-linux`, `core-vchan-xen`, `app-linux-usb-proxy`):** Consulted as wire-protocol and service specifications (vchan ports, message framing, feature names, service conventions). No Qubes GPL/Python/C source files were copied into Redox Xen/Qubes crates; protocol behavior was implemented from scratch in Rust and noted in source comments where relevant.
3. **Linux & USB/xHCI specifications:** Xen public headers/protocol specs (grant tables, event channels, XenStore, `vbd`, `netif`), USB 2.0 / 3.2, xHCI 1.2b, HID 1.11, and Linux USB/Xen protocol behavior were referenced as specifications and verified by marker checks (no GPL or third-party copyright headers copied into added Rust source). Note that marker checks establish clean boundaries at source/header level rather than a line-by-line similarity audit against external repositories.

## 4. License

1. Upstream Redox OS files retain their existing MIT notices and attributions.
2. New guest agents, drivers, kernel additions, Orbital Qubes mode, and Drop 1 packaging recipes created for this project are licensed under the **MIT License**, matching Redox OS.

## 5. Verification status

1. **Static & host unit testing:** Drop 1 RC1 Group A commits passed `277` host unit tests across `xhcid`, `usbhubd`, `usbscsid`, `usbhidd`, and `qubes-usb`, clean `x86_64-unknown-redox` cross-compiles, and multi-round independent AI static/concurrency review across USB, storage, HID, and USB/IP components.
2. **Independent human security audit:** Not yet performed.
3. **Live hardware verification:** Drop 1 intentionally ships after basic HVM/RPM smoke verification and does not wait for extended multi-run hardware soaks, reflecting Redox OS's early experimental maturity compared to the BSD guests.

## 6. Upstream contribution policy

Upstream Redox OS does not accept LLM-generated contributions (`CONTRIBUTING.md`). Accordingly, none of the AI-generated guest additions in this fork are offered upstream to Redox OS, and any public release carries this provenance notice.
