# Tester guide: Redox OS guest templates for Qubes OS 4.3 (Drop 3, `0.9.0-3`)

Time needed: about 15–20 minutes. Downloads: `qubes-template-redox-0.9.0-3.noarch.rpm` (desktop), `qubes-template-redox-minimal-0.9.0-3.noarch.rpm` (base), ~`86 KiB` (`88 KB`) for `qubes-kernel-redox-pvh` (optional `PVH`, unchanged from Drop 2), and ~`27.7 MiB` (`29.1 MB`) for Track 2 `redox-qubes-packages-0.9.0-3.tar.gz`. The release's signed `SHA256SUMS` lists the exact sizes and checksums.

Before installing, read [INSTALL-REDOX.md](INSTALL-REDOX.md) and confirm the OpenPGP release key fingerprint against the [Qubes forum announcement](https://forum.qubes-os.org/t/freebsd-openbsd-opnsense-and-redox-os-as-qubes-4-3-guests-near-parity-with-a-linux-qube-looking-for-testers/44607).

## 1. Template setup and AppVM creation

Install `redox`, `redox-minimal`, or both via `qvm-template install --enablerepo=qubes-redox-guest`, then configure recommended resources on the template:

    qvm-prefs redox memory 1024
    qvm-prefs redox maxmem 2048
    qvm-prefs redox vcpus 2
    qvm-prefs redox qrexec_timeout 300

Create an AppVM from the template, set its memory and timeout explicitly (Qubes AppVMs do not inherit `memory` or `qrexec_timeout` from templates), and launch the Orbital terminal:

    qvm-create --class AppVM --template redox --label green redox-test
    qvm-prefs redox-test memory 1024
    qvm-prefs redox-test maxmem 2048
    qvm-prefs redox-test vcpus 2
    qvm-prefs redox-test qrexec_timeout 300
    qvm-start redox-test
    qvm-run redox-test /usr/bin/orbterm-qubes

You can also launch the terminal from the Qubes application menu (`redox-orbterm.desktop`). Both templates boot in Hardware-assisted Virtual Machine (`HVM`, default `virt_mode=hvm`, `kernel=''`) with zero `dom0` changes, and also support optional Paravirtualized Hardware (`PVH`, zero QEMU stubdomain) on the exact same root disk once `qubes-kernel-redox-pvh` (or `redox-pvh-2`) is installed.

If you upgrade a template installed from Drop 1 or Drop 2 in place, it very likely lacks its Qubes features. Installing Drop 3 fixes it. After an in-place upgrade, run this once in `dom0`:

    qvm-run -u root --service <template> qubes.PostInstall

## 2. Checks to run (compare with a Linux AppVM)

Run through as many checks below as you have time for, and report both passes and failures (along with Qubes version and hardware details if reporting an issue):

1. **Lifecycle (`qvm-start`, `qvm-shutdown`):** Start `redox-test`, run `qvm-run -p redox-test 'uname -a'`, then run `qvm-shutdown --wait redox-test` and confirm clean halt. Also test low memory (`400` MiB) if helpful.
2. **Orbital GUI & keyboard (`redox` desktop):** Open `orbterm-qubes`. Verify window borders, typing, window move/resize, keyboard layout handling (six keymaps supported), and clean close (`kill` / window close with zero `os error 19` or `EINTR` panic in logs).
3. **Minimal base console handoff (`redox-minimal`):** Create an AppVM on `redox-minimal`, confirm it shows a clean VGA/console window immediately without waiting `20` seconds for Orbital, and check `qubes-pkg` presence (`/usr/bin/qubes-pkg`).
4. **Optional `PVH` mode switch & rollback:** Install `qubes-kernel-redox-pvh-29bc072-1.noarch.rpm` in `dom0` (see [INSTALL-REDOX.md](INSTALL-REDOX.md#5-optional-switching-to-pvh-mode-redox-pvh-2-zero-stubdomain)), switch `redox-test` to `virt_mode=pvh` and `kernel=redox-pvh-2`, verify faster stubdomain-free boot plus Orbital GUI and `/home` file persistence across the `HVM` -> `PVH` -> `HVM` transition. Drop 3 fixes a `PVH` boot stall on CPUs without the TSC-deadline timer (most likely AMD CPUs); please report your CPU model and whether `PVH` now boots without pressing keys on the console.
5. **Qubes Clipboard:** Copy text inside `orbterm-qubes`, press `Ctrl+Shift+C`, paste (`Ctrl+Shift+V`) into a Linux qube, and reverse the direction back into `redox-test`.
6. **qrexec & `qvm-copy`:** Test `qvm-run -p -u user redox-test 'echo ok'` and `qvm-run -p -u root redox-test 'echo ok'`. Use `qvm-copy` from `redox-test` to a Linux qube (check `~/QubesIncoming/redox-test/`) and from a Linux qube into `redox-test`.
7. **Template vs. private home persistence:** In `redox-test`, write a file under your home directory (`~/`), shut down, and restart; confirm the file survives (`xbd1`). Confirm changes under `/etc` revert to the template copy on AppVM restart.
8. **Block attach (`qvm-block`):** Attach a test block device from another qube with `qvm-block attach` and check `/scheme/disk.xen-vbd` and raw block visibility; detach cleanly while running.
9. **Networking (`sys-firewall`):** Ensure `redox-test` has `netvm=sys-firewall`, test DNS resolution and HTTPS/HTTP fetch, and try changing `netvm` at runtime (`qvm-prefs redox-test netvm ...`).
10. **Time & timezone sync:** Run `date` inside `redox-test` right after boot and confirm it matches `dom0` time and timezone (`qubes-sync-time` syncs at boot and every 6 hours).
11. **Memory balancing:** Keep `maxmem 2048` above `memory 1024` and observe `xen-balloon` / `meminfo-writer` reporting in Qubes Manager.
12. **Audio playback:** Play a test audio file/tone from `redox-test` and verify `qubes-audio` delivers sound through `sys-audio`/`dom0`.
13. **Updates proxy (`qubes-pkg`):** Verify `qubes-pkg` reaches the Qubes updates proxy (`127.0.0.1:8082`) when upgrading or adding non-system applications on `redox` or `redox-minimal`. Note: core Xen/Qubes drivers, kernel, bootloader, and protected OS crates remain guarded in `/etc/pkg/packages.toml` and ship via template upgrades (`qvm-template upgrade`).
14. **Qubes updater (`qubes-vm-update`):** Run the Qubes updater on a Redox template. It should start the template, report "nothing to update" when you installed no apps, and shut the template down cleanly. If you installed an app with `qubes-pkg install`, run the updater again and report the result; this case is untested. The updater updates only apps installed from a package repository, never the kernel, base, `orbital` or `orbterm`.
15. **Experimental USB attach (`qvm-usb`):** Attach a disposable test USB Human Interface Device (`HID`) or block stick via `qvm-usb attach redox-test ...` and verify basic functionality and clean detach. Remember Redox lacks a FAT driver for mounted USB sticks; test with raw block inspection or supported filesystems.
16. **Track 2 modular bundle (advanced builders):** Verify `redox-qubes-packages-0.9.0-3.tar.gz.asc`, run `./install-overlay.sh --dry-run`, and follow [REDOX-GUIDE.md](REDOX-GUIDE.md).

## 3. Known limitations and rough edges (Drop 3)

Please keep these documented limitations in mind before filing bugs:

1. **Early preview without extended soak suites:** Drop 3 passed a full rehearsal on the final RPMs across both templates and both `HVM` and `PVH` modes, but ships without multi-run overnight hardware soak suites.
2. **Small native app catalog:** `redox` ships Orbital + `orbterm-qubes` + core utilities (`orbutils`: `launcher`, `viewer`, `background`, `orblogin`). There is no modern web browser or office suite on Redox OS.
3. **Thin shell & POSIX utilities:** Default shell is `ion` (`/usr/bin/bash` is also included). `sed`, `awk`, `python3`, and `perl` are not installed, and Redox's `grep` does not implement `-a`, `-E`, or `-e`.
4. **No FAT filesystem driver in the image:** USB mass-storage devices (`qvm-usb` / `qvm-block`) work at the raw block level, not mounted FAT32 flash drives.
5. **No network-qube or PCI-passthrough roles:** Do not assign `redox` or `redox-minimal` as `sys-net`, `sys-firewall`, or `sys-usb`. Only AppVM usage is supported.
6. **Slower bulk networking:** `xen-netfrontd` functional parity works (including runtime `netvm` switching), but sustained bulk throughput lags a Linux qube.
7. **Intermittent `ls /scheme` hang:** An occasional hang in `ls /scheme` (~1 in 150 calls) has been observed in testing and remains open.
8. **Experimental USB stack:** USB/xHCI, USB HID, USB mass storage, and Qubes USB import include Group A hardening; real-hardware testing with community devices and clear `vid:pid` reports are welcome.
9. **`PVH` fix untested on AMD:** The test bench is Intel. The test forced TSC-deadline off to run the same code path.
10. **Updater limits:** Updating an installed app through the Qubes updater is untested. System parts and this fork's `orbital` and `orbterm` update only with a new template.
11. **Older templates lack Qubes features:** Templates installed from Drop 1 or Drop 2 very likely lack their Qubes features. This is inferred, not tested on an older install. See section 1 for the fix.

## 4. Reporting feedback

Reply in the [Qubes forum thread](https://forum.qubes-os.org/t/freebsd-openbsd-opnsense-and-redox-os-as-qubes-4-3-guests-near-parity-with-a-linux-qube-looking-for-testers/44607) with:

1. Which checks above passed or failed on your Qubes OS 4.3 system.
2. Whether you tested `redox` desktop, `redox-minimal`, `HVM`, `PVH` (`redox-pvh-2`), or Track 2 modular packages.
3. Your CPU model, Qubes OS 4.3 `dom0` kernel/Xen versions, any attached USB device `vid:pid`, and relevant guest logs from `/scheme/logging/xen/<daemon>/` (plus `dom0` `/var/log/qubes/guid.<vm>.log` if reporting GUI issues).
