# Release notes: Redox OS Drop 1 RC1 (`qubes-template-redox-0.9.0-1`)

Status: **Drop 1 release (`0.9.0-1`).** Release candidate disk images, signed production RPM (`qubes-template-redox-0.9.0-1.noarch.rpm`), `repomd.xml` / `SHA256SUMS` digests, and live HVM AppVM RPM install sanity check (`8/8` checks passed, `9s` boot, `0` failures) are verified. Drop 1 intentionally ships without waiting for multi-run hardware soak testing.

## 1. Source revisions (RC1)

| Component | Branch / role | Commit |
|---|---|---|
| Base userland, Xen/Qubes agents, USB stack | Drop 1 RC1 base | `4e6caaca46e268cc4e8162e18dcbb2d99b16b5c4` (`4e6caaca`) |
| Redox kernel (Xen HVM) | Drop 1 RC1 kernel | `80e18e9f36bd3bb08a61f1e4e4f32e07c24dce68` (`80e18e9f`) |
| Bootloader (HVM BIOS) | Embedded build input | `f586775` (`7776bdcc`) |

## 2. Verified RC1 disk images

| Artifact | Size (bytes) | SHA-256 | Role |
|---|---|---|---|
| `redox-xen-rc1-prod-hvm.img` | `536870912` | `a77ce981eaca7b7e5e16e04b6585094ecb9dc9ce3c81d560d1091a10ddee42b7` | Raw HVM production template root image (Orbital included, excludes internal test/debug remote-execution harnesses) |
| `redox-xen-rc1-prod-hvm.img.gz` | `111912231` | `d9f82daf7ebf1cee6ff8cf2a9c588392fd0dc1f4ca32d00afdc4967e6b149bd2` | Compressed production template root image |

## 3. Template RPM & repository metadata

| Item | Status | Value / Notes |
|---|---|---|
| Package name & version | Signed | `qubes-template-redox-0.9.0-1.noarch.rpm` |
| Signed RPM size & SHA-256 | Verified | `59748073` bytes (~`57` MB), SHA-256 `1c665bf8d83fed515d9169057855355d0f56997bf1e7f6777c82aca026e9592c` |
| Unsigned RPM SHA-256 | Verified | `454ee143de9eea07e2ac1e58d3a1778a29954fd0751af3f31643c95960d3ab9d` |
| `repodata/repomd.xml` SHA-256 | Verified | `27d281724dd01c5ac0178c7607805fbb1472493025a3540f205977e5560c3f48` |
| `SHA256SUMS` SHA-256 | Verified | `0acb0b02b1249b24b9143a0f28f1ae99f26750b235faca78eaf7fd33814d54a1` |
| Template metadata (`template.conf`) | Packaged & verified | `virt-mode=hvm`, `kernel=`, `qrexec=1`, `gui=1`, `redox-orbterm.desktop` |
| Repository URL & tag | Configured | `https://nio692001.github.io/qubes-redox-guest/templates/r4.3/` (release tag `redox-drop1`, `.repo`: `dom0/qubes-redox-guest.repo`) |
| OpenPGP release key | Confirmed | Primary `68A2907FEDF3499F11AC01172B878FCC2AE93423` / subkey `983BF3F363E1F669CF4A3BB3194A4118655619FB` (`dom0/RPM-GPG-KEY-qubes-redox-guest`, SHA-256 `af9eabcc2ec85b33bda5edf840c1b20d7054038446dbe72bae5ae7f366abee6f`) |

## 4. Key changes included in RC1

1. **USB, xHCI, and Qubes USB import hardening (Group A):**
   1a. Bounded xHCI extended capability traversal, controller-authoritative speed ID lookup (with narrow PSIV fallback for controllers omitting a valid table), controller `PAGESIZE` scratchpad checks, 64 KiB DMA physical boundary splitting, and Endpoint 0 halt/dequeue recovery ordering.
   1b. Hardware quiescence before slot teardown and port-lock serialization against disconnect/reconnect races.
   1c. `usbscsid` multi-block short-read handling, SCSI capacity bounds, and Bot/SCSI error recovery.
   1d. `usbhidd` multi-packet report sizing without cross-report over-reads, plus `usbhubd` child failure isolation and port overcurrent/debounce timing.
   1e. `qubes-usb-import` atomic startup readiness locking, cancellation submission-identity checks across sequence wraparound, and `Arc<[u8]>` zero-copy read paths.
2. **Self-contained HVM Desktop AppVM experience:**
   2a. Ships Orbital (`orbital-qubes` + `orbterm-qubes`), Qubes clipboard, appmenus (`redox-orbterm.desktop`), `qrexec`, `qvm-copy`, `qubes-sync-time`, `xen-balloon`/`meminfo-writer`, `xen-blkfrontd`, `xen-netfrontd`, `qubes-audio`, and `qubes-pkg` updates proxy support.
   2b. Production image excludes internal test/debug remote-execution harnesses.

## 5. Verification gate status

### 5a. Passed offline checks

| Check | Status | Details |
|---|---|---|
| Host unit tests (`xhcid`, `usbhubd`, `usbscsid`, `usbhidd`, `qubes-usb`) | **PASSED** | `277` tests passing (`273` crate tests + `4` HID descriptor tests) |
| Redox target cross-build (`x86_64-unknown-redox`) | **PASSED** | Clean workspace build; zero warnings on `xhcid`, `usbhubd`, `qubes-usb` |
| Independent Group A static/concurrency review | **PASSED** | Multi-round independent static/concurrency review sign-off |
| RPM recipe dry-run (`build-rpm.sh` + `rpmbuild`) | **PASSED** | Validated both raw `.img` and compressed `.img.gz` paths with exact 6-entry payload list |

### 5b. Hardware smoke and signing verification

| Item | Status | Details |
|---|---|---|
| Production RPM packaging & offline signing | **PASSED** | `qubes-template-redox-0.9.0-1.noarch.rpm` signed with OpenPGP release key `68A2907FEDF3499F11AC01172B878FCC2AE93423` (`59748073` bytes, SHA-256 `1c665bf8d83fed515d9169057855355d0f56997bf1e7f6777c82aca026e9592c`) |
| Quick HVM / RPM install sanity check | **PASSED** | Single-run RPM install + AppVM boot rehearsal passed all `8/8` guest checks (`vm-prefs`, `qrexec-root`, `qrexec-user`, `pv-disk`, `image-id`, `bsp-apic-id`, `prod-discipline`, `home-persist`; `0` failures, `9s` boot, clean teardown) |
| Repository metadata (`repomd.xml` / `SHA256SUMS`) | **GENERATED** | `repomd.xml` + `SHA256SUMS` generated and hashed; awaiting final detached/clearsign verification and GitHub Pages + Release push to `Nio692001/qubes-redox-guest` |

### 5c. Explicitly NOT gating Drop 1

| Deferred validation | Decision | Rationale |
|---|---|---|
| Extended multi-run / overnight hardware soak tests | **DEFERRED (not gating Drop 1)** | Owner chose to publish this less-polished first Drop 1 preview without waiting for soaks because Redox OS is earlier-stage than the BSD guests |
