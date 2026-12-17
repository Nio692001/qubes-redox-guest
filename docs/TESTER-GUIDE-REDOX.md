# Tester guide: Redox OS desktop AppVM template (Drop 1)

Time needed: about 15 minutes. Download size: ~57 MB (`59.7 MB` RPM package, 512 MiB raw template volume).

Before installing, read [INSTALL-REDOX.md](INSTALL-REDOX.md) and confirm the repository OpenPGP key fingerprint against the [Qubes forum announcement](https://forum.qubes-os.org/t/freebsd-openbsd-opnsense-and-redox-os-as-qubes-4-3-guests-near-parity-with-a-linux-qube-looking-for-testers/44607).

## 1. Template setup and AppVM creation

After installing `redox` via `qvm-template install redox`, set the recommended resources on the template:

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

You can also launch the terminal from the Qubes application menu (`redox-orbterm.desktop`).

Note: Drop 1 uses HVM mode (`virt_mode=hvm`, `kernel=''`) and boots from the built-in Redox BIOS bootloader inside the template disk image. No dom0 kernel or stubdomain customization is required.

## 2. Checks to run (compare with a Linux AppVM)

Run through as many checks below as you have time for, and report both passes and failures (along with Qubes version and hardware details if reporting an issue):

1. **Lifecycle (`qvm-start`, `qvm-shutdown`):** Start `redox-test`, run `qvm-run -p redox-test 'uname -a'`, then run `qvm-shutdown --wait redox-test` and confirm clean halt.
2. **Orbital GUI & keyboard:** Open `orbterm-qubes`. Verify window borders, typing, window move/resize, and keyboard layout handling (six keymaps supported).
3. **Qubes Clipboard:** Copy text inside `orbterm-qubes`, press `Ctrl+Shift+C`, paste (`Ctrl+Shift+V`) into a Linux qube, and reverse the direction back into `redox-test`.
4. **qrexec & `qvm-copy`:** Test `qvm-run -p -u user redox-test 'echo ok'` and `qvm-run -p -u root redox-test 'echo ok'`. Use `qvm-copy` from `redox-test` to a Linux qube (check `~/QubesIncoming/redox-test/`) and from a Linux qube into `redox-test`.
5. **Template vs. private home persistence:** In `redox-test`, write a file under your home directory (`~/`), shut down, and restart; confirm the file survives (`xbd1`). Confirm changes under `/etc` revert to the template copy on AppVM restart.
6. **Block attach (`qvm-block`):** Attach a test block device from another qube with `qvm-block attach` and check `/scheme/disk.xen-vbd` and raw block visibility; detach cleanly while running.
7. **Networking (`sys-firewall`):** Ensure `redox-test` has `netvm=sys-firewall`, test DNS resolution and HTTPS/HTTP fetch (or `qubes-pkg` update check), and try changing `netvm` at runtime (`qvm-prefs redox-test netvm ...`).
8. **Time & timezone sync:** Run `date` inside `redox-test` right after boot and confirm it matches dom0 time and timezone (`qubes-sync-time` syncs at boot and every 6 hours).
9. **Memory balancing:** Keep `maxmem 2048` above `memory 1024` and observe `xen-balloon` / `meminfo-writer` reporting in Qubes Manager.
10. **Audio playback:** Play a test audio file/tone from `redox-test` and verify `qubes-audio` delivers sound through `sys-audio`/dom0.
11. **Updates proxy (`qubes-pkg`):** In the template qube (`redox`, which has no direct netvm), verify `qubes-pkg` reaches the Qubes updates proxy (`127.0.0.1:8082`). Note: core Xen/Qubes drivers, kernel, bootloader, and Orbital updates ship via new template RPMs (`qvm-template upgrade redox`).
12. **Experimental USB attach (`qvm-usb`):** Attach a disposable test USB Human Interface Device (HID) or block stick via `qvm-usb attach redox-test ...` and verify basic functionality and clean detach. Remember Redox lacks a FAT driver for mounted USB sticks; test with raw block inspection or supported filesystems.

## 3. Known limitations and rough edges (Drop 1)

Please keep these documented limitations in mind before filing bugs:

1. **Intentionally early preview without soak testing:** Redox OS is considerably earlier-stage and less mature than the BSD guest templates. Drop 1 is posted early for curious testers without waiting for multi-run hardware soak tests, so expect rough edges and help report what breaks first.
2. **Very small native app catalog:** Drop 1 showcases OS and Qubes integration (Orbital desktop, `orbterm-qubes`, system utilities). There is no modern web browser or office suite on Redox OS.
3. **Thin shell & POSIX utilities:** The default interactive shell is `ion` (`/usr/bin/bash` is also available at that path). `sed`, `awk`, `python3`, and `perl` are not installed, and Redox's `grep` does not implement `-a`, `-E`, or `-e`.
4. **No FAT filesystem driver in the image:** USB mass-storage devices (`qvm-usb` / `qvm-block`) work at the block level, but FAT32-formatted flash drives cannot be mounted directly without formatting for a supported filesystem or using raw block I/O.
5. **HVM only:** Drop 1 runs in HVM mode only. Paravirtualized Hardware (PVH) mode requires a custom dom0 Xen boot shim that is intentionally omitted from Drop 1 so dom0 stays unmodified.
6. **No network-qube or PCI-passthrough roles:** Do not assign `redox` as `sys-net`, `sys-firewall`, or `sys-usb`. Only Desktop AppVM usage is supported.
7. **Slower bulk networking:** `xen-netfrontd` functional parity works (including runtime `netvm` switching), but sustained bulk throughput lags a Linux qube.
8. **Intermittent `ls /scheme` hang:** An occasional hang in `ls /scheme` (~1 in 150 runs) has been observed in testing and remains open.
9. **Experimental USB stack:** USB/xHCI, USB HID, USB mass storage, and Qubes USB import recently completed major concurrency and specification hardening (Group A); real-hardware testing with community devices is specifically welcome, alongside clear hardware IDs if any device misbehaves.

## 4. Reporting feedback

Reply in the [Qubes forum thread](https://forum.qubes-os.org/t/freebsd-openbsd-opnsense-and-redox-os-as-qubes-4-3-guests-near-parity-with-a-linux-qube-looking-for-testers/44607) with:

1. Which checks above passed or failed on your Qubes OS 4.3 system.
2. Your CPU model, Qubes OS 4.3 dom0 kernel/Xen versions, and any attached USB device `vid:pid` if testing `qvm-usb`.
3. Relevant guest logs from `/scheme/logging/xen/<daemon>/` (or `/var/log/`) inside `redox-test` plus dom0 guest console logs if a VM fails to boot.
