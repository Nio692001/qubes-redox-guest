# Release notes: Redox OS Drop 2 (`0.9.0-2`, tag `redox-drop2`)

**Drop 2 passed all six hardware checks on Qubes OS 4.3.** All three RPM signatures, the modular archive signature, both repository signatures and all five entries in `SHA256SUMS` verified. Section 5 lists the tests and their limits.

Drop 2 combines all Orbital/`qubes-gui`/`orbterm-qubes` fixes for the Drop 1 (`0.9.0-1`) bug report together with the full BSD-aligned two-track release: Desktop template (`redox`), Minimal base template (`redox-minimal`), optional `dom0` `PVH` kernel shim (`qubes-kernel-redox-pvh` / `redox-pvh-2`), and Track 2 modular packages + source guide (`REDOX-GUIDE.md`).

## 1. Community bug fixes included in `0.9.0-2`

Drop 1 (`0.9.0-1`) left HVM AppVMs with a blank unclosable whole-screen window and caused `/usr/bin/orbterm-qubes` to panic with `terminal: failed to get display size: "No such device (os error 19)"`. Drop 2 fixes all three root causes plus two follow-on polish items:

1. **Upstream Orbital desktop packages included in `qubes-template-redox`:**
   1a. Baked all nine required upstream non-system packages (`orbital`, `orbdata`, `orbterm`, `orbutils`, `libxkbcommon`, `xkeyboard-config`, `libxcb`, `libxau`, `libxml2`) directly into the `redox` desktop root image (`38` existing base packages untouched + `9` added = `47` installed entries, `46` `.pkgar_head` manifests, `60/60` verified relative symlinks, `249M`/`509M` used / `261M` free).
   1b. `orbdata` supplies `/usr/share/ui/orbital.toml`, Fira Sans/Mono fonts, icons, and desktop files so `qubes-gui-session` launches `orbital-qubes`, `/scheme/orbital` registers cleanly, and `orbterm-qubes` launches normally.
2. **HVM early-framebuffer display handoff and `0600` provider socket in `qubes-gui`:**
   2a. Changed `display.qubes` registration from `early = true` to `early = false` so `inputd` cleanly hands off from `vesad` (`display.vesa`) in HVM boots.
   2b. Bound `/var/run/qubes/qubes-gui` synchronously with root-only `0600` permissions (failing closed if `chmod` fails) before `daemon.ready()` so `31_qubes-gui-session.service` (`orbital-qubes`) connects without racing; gated the 20-second provider wait on listener readiness so `redox-minimal` shows the console window immediately; and clarified the fallback diagnostic message when only font assets vs the Orbital binary are missing.
   2c. Both production images use the same updated executable for `/usr/bin/qubes-startapp` and `/etc/qubes-rpc/qubes.StartApp`. A test-only service was removed.
3. **`orbterm-qubes` `EINTR`, monotonic child-exit polling, and non-blocking PTY backpressure (`e31ecbc4`):**
   3a. Added `EINTR` (Interrupted system call) retries across Redox `EventQueue`, PTY open/`grantpt`/`unlockpt`/`TIOCSWINSZ` setup/resize, `poll_child_exited`, and PTY read/write (`src/{eintr.rs,getpty.rs,handle.rs,main.rs}`).
   3b. Added a `/scheme/time/4` (`CLOCK_MONOTONIC`) timer (`200 ms` idle child polling, `10 ms` write retry) so silent shell exit is detected reliably even when `ptyd` produces no read event.
   3c. Switched PTY input draining to `drain_input_nonblocking` so short writes and `WouldBlock` backpressure preserve unwritten suffix bytes without losing keystrokes or killing the child shell.

## 2. Two-track deliverables (`0.9.0-2` / `29bc072-1`)

1. **Track 1A — `qubes-template-redox-0.9.0-2.noarch.rpm` (`redox` desktop template):** dual `HVM` + `PVH` root image with full Orbital desktop, `orbterm-qubes`, Xen/Qubes agents, and Group A USB support.
2. **Track 1B — `qubes-template-redox-minimal-0.9.0-2.noarch.rpm` (`redox-minimal` base template):** dual `HVM` + `PVH` compact CLI/console base image (`214M`/`509M` used, `296M` free) without the Orbital package overlay (`38` base packages intact, console handoff active, `qubes-pkg` ready).
3. **Track 1C — `qubes-kernel-redox-pvh-29bc072-1.noarch.rpm` (`redox-pvh-2` `dom0` shim):** optional `dom0` RPM installing `/var/lib/qubes/vm-kernels/redox-pvh-2/{vmlinuz,initramfs}` so users can run either `redox` or `redox-minimal` in `PVH` mode (zero QEMU stubdomain) with zero disk conversion and clean rollback to `HVM`.
4. **Track 2 — `redox-qubes-packages-0.9.0-2.tar.gz` + [REDOX-GUIDE.md](REDOX-GUIDE.md):** modular deterministic `.tar` overlays (`kernel`, `agents`, `gui`, `usb`, `pvh`), checksum/path-safe `install-overlay.sh`, from-source patch diffs (`redox/`), and RPM build recipes (`rpm/`).

## 3. Source revisions

| Component | Branch / role | Commit / digest |
|---|---|---|
| Base userland, Xen/Qubes agents, USB stack, `qubes-gui` | Drop 2 base | `f8ce40b5a67f918d25cc39bef5c46a514a5c6093` (`f8ce40b5`) |
| Redox kernel (Xen `HVM` / `PVH`) | Drop 2 kernel | `80e18e9f36bd3bb08a61f1e4e4f32e07c24dce68` (`80e18e9f`) |
| `orbterm` Qubes terminal (`orbterm-qubes`) | Drop 2 terminal | `e31ecbc4cdf8e69aced3044b7ba295776da7bd9f` (`e31ecbc4`) |
| Bootloader (`HVM` BIOS) | Embedded in root images | `f586775` (`7776bdcc`) |
| Bootloader (`PVH` `dom0` shim, `redox-pvh-2`) | Base `f3d9261` -> target `29bc072` | `1f4e44fbd1e37675845bf17f3f07882eecd497355c7184dd2196ec84454d5ca4` (`221,112` B `vmlinuz`) + `ad7facb2586fc6e966c004d7d1d16b024f5805ff7cb47c7a85dabd8b48892ca7` (`4,096` B zero `initramfs`) |

## 4. Verified disk images and release artifacts

### 4a. Assembled disk images (verified raw and gzip)

| Artifact | Size (bytes) | SHA-256 | Role |
|---|---|---|---|
| `redox-xen-rc2-prod-hvm.img` | `536870912` | `5c9a6244ee2116e140875535625aef01b3549fdfad5ec7c915f02a5735c34e82` | Raw Drop 2 desktop root image (`HVM` + `PVH` ready) |
| `redox-xen-rc2-prod-hvm.img.gz` | `126569644` | `30c3cbfa25a4bf6fda05b61819ac0845c19c449a38cd20049eaf99fa427fa34f` | Compressed desktop root image |
| `redox-xen-rc2-minimal-hvm.img` | `536870912` | `3836af2ad2e9f71a0363a0e5c1d6780a4324114ab08188ede225f9a09ea26666` | Raw Drop 2 minimal base root image (`HVM` + `PVH` ready) |
| `redox-xen-rc2-minimal-hvm.img.gz` | `111989922` | `30a849a390ebe665bce8fbc091280b8e5a06865194940b6a3ee9e14b958bad46` | Compressed minimal base root image |

### 4b. Release downloads

| Artifact | Size (bytes) | SHA-256 of download | Signature |
|---|---|---|---|
| `qubes-template-redox-0.9.0-2.noarch.rpm` | `70051019` | `93faf274c7c72ab5ed4aa48c2df5e1391848ebeee6e31ede678c3afaf412a8e9` | RPM signature verified |
| `qubes-template-redox-minimal-0.9.0-2.noarch.rpm` | `59820238` | `4a85593fef6d55f21743fe0ce1d21d3c6e8746c6ce5ff817e9042e4fef48d9cf` | RPM signature verified |
| `qubes-kernel-redox-pvh-29bc072-1.noarch.rpm` | `87665` | `bef133cb3e59b11a2c467515ecdf10d7ebaa2d9c821dcc3bbc1b535ac464a2cb` | RPM signature verified |
| `redox-qubes-packages-0.9.0-2.tar.gz` | `23291742` | `e09b6cc8c0027cb85e3e5372b8e0d0d4ec5e00d4125915f1cfc3b663064274a3` | Detached signature verified |
| `repodata/repomd.xml` | — | `330deedd8f30f87f8ff91902a2d20ca7d1916907ed08a55e751171bccbf25fed` | Detached signature verified |
| `SHA256SUMS` | — | `1024da233efdbbdef6037d8c28bccefd9a790b1543bd0643e6d05daeb68d2241` | Cleartext signature verified |

OpenPGP release key: primary `68A2907FEDF3499F11AC01172B878FCC2AE93423` / subkey `983BF3F363E1F669CF4A3BB3194A4118655619FB` ([dom0/RPM-GPG-KEY-qubes-redox-guest](../dom0/RPM-GPG-KEY-qubes-redox-guest), SHA-256 `af9eabcc2ec85b33bda5edf840c1b20d7054038446dbe72bae5ae7f366abee6f`).

## 5. Verification results

The hardware rehearsal used unsigned RPMs. After signing, the package headers and payloads matched those tested on hardware. The offline publishing test used a local Git repository and a simulated release service.

| Suite / check | Status | Observed details |
|---|---|---|
| Rust host unit tests (`qubes-gui`, `orbterm`, Group A USB) | **PASSED** | `294` passing tests (`277` Group A USB/xHCI/USB-IP + `7` `qubes-gui` + `10` `orbterm` `-D warnings`) + clean `x86_64-unknown-redox` cross-builds |
| Independent review | **Partial** | Earlier reviews covered Group A USB and the GUI and terminal changes. Independent review of the packaging and publication scripts was waived for Drop 2. |
| Live Qubes 4.3 `files` & `install-rpms` rehearsal | **PASSED** | Both template RPMs extracted and post-processed cleanly (`virt_mode=hvm`, `kernel=''`); `qubes-kernel-redox-pvh` `vmlinuz`/`initramfs` matched live `redox-pvh-2` byte-for-byte via `cmp -s`; Track 2 bundle `SHA256SUMS`, `--dry-run`, and `--root` extraction passed |
| Live Desktop `HVM` (`1024 MiB` & `400 MiB`) | **PASSED** | Booted in `12s` (`1024 MiB`), `13s` reboot persistence, `9s` (`400 MiB`); `fbcond` handoff to `display.qubes`; `orbital-qubes` + `/scheme/orbital` + `window provider connected`; `srw-------` `0600` socket; `orbterm-qubes` alive at both sizes and clean `SIGTERM` exit with `0` panics / `os error 19` / `EINTR` |
| Live Desktop `PVH` (`redox-pvh-2`, `1024 MiB`) | **PASSED** | Booted in `7s` with `virt_mode=pvh` and `kernel=redox-pvh-2`; `srw-------` socket, `orbital-qubes` connected, `orbterm-qubes` alive + clean `SIGTERM` exit, and `/home` data persisted across `HVM` -> `PVH` switch |
| Live Minimal base `HVM` & `PVH` | **PASSED** | Booted `HVM` in `13s` and `PVH` in `12s`; verified zero Orbital files, `qubes-startapp == qubes.StartApp`, `srw-------` socket, immediate console `window shown` without 20-second provider wait in both modes, and cross-mode `/home` persistence; clean teardown (`left=0`) |
| Offline release signing/repo/publish pipeline test | **PASSED** | Negative tampering rejections + full idempotent sign -> metadata -> final verify -> pages -> fast-forward non-force git update test suite passed with throwaway GPG key |
