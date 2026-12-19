# Provenance and licensing: Redox OS guest fork for Qubes OS 4.3 (Drop 2)

## 1. Scope

This document describes authorship, licensing and source provenance for the Xen and Qubes OS guest additions in this Redox OS Drop 2 (`0.9.0-2`) release:

1. Userspace Xen frontends and Qubes agents (`xenbusd`, `xen-blkfrontd`, `xen-netfrontd`, `xen-consoled`, `xen-control`, `xen-balloon`, `xen-vchan`, `qrexec-agent`, `qfile`, `qubesdb-agent`, `qubes-gui`, `qubes-audio`, `qubes-usb`, `qubes-private`, `qubes-pkg` updates proxy support).
2. Redox kernel additions for Xen `HVM` and `PVH` guests (grant tables, event channels, unmap notifications, IRQ/APIC helpers).
3. Bootloader updates: `HVM` BIOS (`f586775`) and `PVH` `dom0` kernel shim (`29bc072`), plus Orbital Qubes window/clipboard/keymap integration and `orbterm-qubes` signal/PTY reliability fixes (`e31ecbc4`).
4. USB / xHCI host, hub, mass-storage, HID, and Qubes USB import hardening (Group A).
5. Drop 2 packaging recipes (`rpm/`) and the Track 2 modular overlay installer (`install-overlay.sh`).

## 2. Authorship

1. **Written by AI, directed by a person.** Almost all of the new code was written by AI coding assistants. The project owner set the goals, the architecture and the security requirements, decided what to accept, ran the build and test machines, and made every publication decision.
2. **The fork's own history** is 312 commits on top of upstream Redox, between 17 November and 17 December 2026. They were made in four ways:
   2a. **17 to 22 November: Claude Code on the web** (Anthropic). 66 commits from this period carry a co-author line naming Claude Opus 5.5 and a link to their Claude Code session. Another 136 from the same work carry neither. The owner states they were made the same way, with Claude Code on the web; their sessions may still be held on claude.ai, but no copy was kept with the project.
   2b. **23 November to 6 December: claude.ai project chats** (Claude). The chat records do not name the model. Commits from this period that carry a co-author line name Claude Opus 5.5.
   2c. **7 to 13 December: Claude Code in the Claude desktop app.** These records name the model on every reply: almost all Claude Opus 5.5, some Claude Fable 5.2.
   2d. **14 to 17 December: a workspace running Claude Code, OpenAI Codex and Google Antigravity side by side.** The last 8 commits come from this period. Our notes from the time say Antigravity wrote them, but no Antigravity session log was kept, so that is not independently evidenced.
3. **OpenAI Codex reviewed; it did not write the fork's code.** The surviving Codex records contain reviews with pass/fail verdicts, run on the models gpt-6.3-astra and gpt-6-luna, and no changes to Redox source. Earlier versions of this document and the README listed Codex as an author. That was wrong.
4. **Copyright note:** under U.S. Copyright Office guidance (2025), copyright protection requires human authorship; code generated largely by AI systems may lack individual human copyright outside human selection, arrangement and review. This notice records those facts so downstream users and reviewers have an accurate record.

## 3. How complete the record is

1. The fork's full commit history is kept, privately. Every released file was checked against it: driver code and patches match the history exactly or once comments are removed. The documentation, RPM specs, `dom0` files and `install-overlay.sh` were written at release time and have no earlier history.
2. Session records survive for the 7 to 13 December work (most commits from that week appear in a session within three hours of being made) and partly for 14 to 17 December. For the earlier work, there are only the claude.ai chat records and the commit messages.
3. **Why the full history and session records are not published.** They contain internal privacy and security information: the names and layout of the build and test machines, test logs and network details. One example: an AI remote-command service used on the test machines, which the release removed. Scrubbing hundreds of commits and hundreds of megabytes of session logs would take a great deal of work and risk missing something, for little benefit to a reviewer. Instead, this document gives an account of the process and two worked examples quoted from the real records. More examples are available on request.

## 4. Worked examples

1. [The fork-time lock deadlock](example-1-relibc-fork-deadlock.md): a stall that only appeared on the test laptop. A first fix in relibc did not end it, and a structural fix did.
2. [The GUI agent and signals](example-2-gui-signal-eintr.md): a review test that stopped the GUI agent for 20 seconds found that any signal crashed the display, and the same class of bug was fixed again later in orbterm.

## 5. Protocol sources and clean-room boundaries

1. **Redox OS (MIT License):** the upstream codebase, drivers, Orbital display server and bootloader served as the baseline.
2. **Qubes OS specifications (`core-qrexec`, `core-qubesdb`, `gui-agent-linux`, `core-agent-linux`, `core-vchan-xen`, `app-linux-usb-proxy`):** consulted as wire-protocol and service specifications (vchan ports, message framing, feature names, service conventions). No Qubes GPL, Python or C source files were copied into the Redox Xen/Qubes crates; protocol behaviour was implemented from scratch in Rust, with notes in source comments where relevant.
3. **Xen, Linux and USB/xHCI specifications:** Xen public headers and protocol specs (grant tables, event channels, XenStore, `vbd`, `netif`), USB 2.0 / 3.2, xHCI 1.2b and HID 1.11 were referenced as specifications. Marker checks found no GPL or third-party copyright headers in the added Rust source. These checks work at header level; no line-by-line similarity audit against other repositories has been done.

## 6. License

1. Upstream Redox OS files and upstream Orbital packages keep their existing MIT / permissive attributions.
2. New guest agents, drivers, kernel and bootloader additions, the Orbital Qubes mode and the Drop 2 packaging recipes are licensed under the **MIT License**, matching Redox OS.

## 7. Verification status

1. **Host unit tests:** counted in the released source, there are 7 `qubes-gui` tests and 10 `orbterm` tests (EINTR, monotonic timer, non-blocking PTY writes). The Drop 2 notes gave 277 USB/xHCI/USB-IP tests; a count of the released source finds 263 (226 in the USB patch and 37 in `qubes-usb`). That figure is being rechecked. The tests also include offline shell pipeline checks and clean `x86_64-unknown-redox` cross-compiles.
2. **Review:** cross-provider AI review (static and concurrency). **Independent human security audit:** not yet performed.
3. **Live hardware verification:** Drop 2 passed live Qubes OS 4.3 hardware verification on both `qubes-template-redox` and `qubes-template-redox-minimal`, in `HVM` (`1024 MiB` and `400 MiB`) and `PVH` (`redox-pvh-2`). The checks covered the Orbital and `orbterm-qubes` lifecycle, console-only handoff, `0600` provider socket permissions, `/home` persistence across modes and Track 2 bundle extraction. Multi-night hardware soak runs are deferred to follow-up work.

## 8. Known gaps in the from-source path

These will be closed in the next drop:
1. The guide's step for the guest agents checks out a Redox base commit (`8ad1aefd3`) from this fork's private history. It is not public, and it carries about 40 changed files outside the released driver and USB code (`netstack`, `pcid`, `rtcd`, `bootstrap`, a patched `redox_syscall`).
2. The patched relibc the release images use (with the fork-time lock fix from example 1) is not published as a patch.
3. The guide's orbterm base commit hash is mistyped.
4. A few internal tracker references remain in `qubes-gui` source comments.

## 9. Upstream contribution policy

Upstream Redox OS does not accept LLM-generated contributions (`CONTRIBUTING.md`). Accordingly, none of the AI-generated guest additions in this fork are offered upstream to Redox OS, and any public release carries this provenance notice.
