# Redox OS guest template for Qubes OS 4.3 — Tester Drop 1

We have a first tester template package ready for **Redox OS** on Qubes OS 4.3: a **Desktop AppVM template** (`qubes-template-redox`, `0.9.0-1`) that installs in **HVM mode** on a stock Qubes 4.3 dom0 without modifying dom0.

### What works today in Drop 1

1. **Self-contained HVM AppVMs (`virt_mode=hvm`, `kernel=''`):** Boots cleanly with QubesDB, `qrexec`, Orbital GUI (`orbital-qubes` / `orbterm-qubes`), and `xen-blkfrontd` / `xen-netfrontd`.
2. **Core Qubes integration:** `qvm-run` (`root` and `user`), two-way `qvm-copy`, persistent `/home` private volume (`xbd1`) across restarts while `/etc` follows the template, `qvm-block`, networking behind `sys-firewall` (including runtime `netvm` changes), `qubes-sync-time` (boot + 6 h sync and timezone), `xen-balloon` / `meminfo-writer`, `qubes-audio`, and `qubes-pkg` behind the Qubes updates proxy (`127.0.0.1:8082`).
3. **Orbital desktop & clipboard:** `orbterm-qubes` via appmenu or `qvm-run`, Qubes clipboard copy/paste with Linux qubes, and 6 supported keyboard layouts.
4. **Experimental `qvm-usb` (block & HID):** Recent USB/xHCI, hub/HID/mass-storage, and Qubes USB import fixes are included; community testing with real USB devices is welcome.

### Honest caveats before you try it

This is **early experimental software** — Redox OS is much less mature than the BSD templates, so we are intentionally releasing this less-polished first preview now without waiting for multi-run hardware soak tests. Expect rough edges and treat it as an interactive OS/Qubes integration preview rather than a daily driver or production qube:

1. **Early no-soak preview:** Built from clean cross-builds, unit tests, and static/concurrency review, then posted early for hands-on testing rather than held behind extended hardware soak suites.
2. **Tiny app catalog & thin POSIX userland:** Ships Orbital + `orbterm-qubes` and core Redox tools — there is no modern web browser or office suite. Default shell is `ion` (`bash` is at `/usr/bin/bash`), while `sed`, `awk`, `python3`, and `perl` are not included and Redox `grep` lacks `-a`, `-E`, and `-e`.
3. **No FAT driver in image:** `qvm-usb` / `qvm-block` work at the raw block level, not mounted FAT32 flash drives.
4. **Desktop AppVM only:** HVM mode only in Drop 1 (PVH requires a dom0 shim not shipped here). Network-qube roles (`sys-net`/`sys-firewall`) and PCI passthrough (`sys-usb`) are not supported.
5. **Known rough edges:** Sustained bulk network throughput is slower than a Linux qube, and a rare intermittent `ls /scheme` hang (~1 in 150 calls) remains open.
6. **AI-assisted provenance:** New Xen/Qubes guest code (MIT-licensed) was written by AI coding assistants (Claude, Codex, and Gemini / Antigravity) under the project owner's direction and review. Because Redox OS upstream does not accept LLM-generated contributions, none of this fork is submitted upstream to Redox. Full disclosure is in `docs/PROVENANCE-REDOX.md`.

### How to install and test (Qubes OS 4.3 dom0)

Download size is ~57 MB (`59.7 MB` RPM package, 512 MiB raw volume). Files and key are hosted at `https://nio692001.github.io/qubes-redox-guest/` (source & docs at `https://github.com/Nio692001/qubes-redox-guest`):

1. Download `RPM-GPG-KEY-qubes-redox-guest` and `qubes-redox-guest.repo` in a disposable qube (`disp-download`), verify the key fingerprint in dom0 (`68A2907FEDF3499F11AC01172B878FCC2AE93423`, signing subkey `983BF3F363E1F669CF4A3BB3194A4118655619FB`, UID `Qubes BSD and Redox guests release key`), and install:

       qvm-run --pass-io disp-download 'cat RPM-GPG-KEY-qubes-redox-guest' | sudo tee /etc/qubes/repo-templates/keys/RPM-GPG-KEY-qubes-redox-guest >/dev/null
       gpg --show-keys /etc/qubes/repo-templates/keys/RPM-GPG-KEY-qubes-redox-guest
       qvm-run --pass-io disp-download 'cat qubes-redox-guest.repo' | sudo tee /etc/qubes/repo-templates/qubes-redox-guest.repo >/dev/null
       qvm-template list --available --repoid=qubes-redox-guest
       qvm-template install redox

   *(If `qubes.PostInstall service failed` appears during install under default timeouts, it is harmless — `template.conf` already configures `virt-mode=hvm`, `qrexec=1`, `gui=1`, and the appmenu.)*

2. Configure HVM template resources, create a test AppVM (setting `memory` and `qrexec_timeout` explicitly on the AppVM as well, since Qubes AppVMs do not inherit those two settings from the template), and start it:

       qvm-prefs redox memory 1024
       qvm-prefs redox maxmem 2048
       qvm-prefs redox vcpus 2
       qvm-prefs redox qrexec_timeout 300
       qvm-create --class AppVM --template redox --label green redox-test
       qvm-prefs redox-test memory 1024
       qvm-prefs redox-test maxmem 2048
       qvm-prefs redox-test vcpus 2
       qvm-prefs redox-test qrexec_timeout 300
       qvm-start redox-test
       qvm-run redox-test /usr/bin/orbterm-qubes

3. Check lifecycle (`qvm-start` / `qvm-shutdown --wait`), clipboard with a Linux qube, `qvm-copy`, home-directory (`~/`) persistence across restart, `qvm-block`, networking behind `sys-firewall`, audio, and (if you have spare hardware) `qvm-usb` block/HID attach & detach.

### Artifact hashes (Drop 1, `0.9.0-1`)

1. `qubes-template-redox-0.9.0-1.noarch.rpm`: SHA-256 `1c665bf8d83fed515d9169057855355d0f56997bf1e7f6777c82aca026e9592c` (`59,748,073` bytes)
2. `repodata/repomd.xml`: SHA-256 `27d281724dd01c5ac0178c7607805fbb1472493025a3540f205977e5560c3f48`
3. `SHA256SUMS`: SHA-256 `0acb0b02b1249b24b9143a0f28f1ae99f26750b235faca78eaf7fd33814d54a1`
4. `redox-xen-rc1-prod-hvm.img.gz`: SHA-256 `d9f82daf7ebf1cee6ff8cf2a9c588392fd0dc1f4ca32d00afdc4967e6b149bd2` (`111,912,231` bytes)

Reports — both what works smoothly and what breaks on real Qubes 4.3 hardware — are very welcome in this thread. Please include your hardware/Xen info and logs from `/scheme/logging/xen/<daemon>/` inside the guest if reporting an issue.
