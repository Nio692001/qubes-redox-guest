# Redox OS Xen PVH bootloader shim patch (Drop 2)

This directory contains the unified Xen Paravirtualized Hardware (`PVH`)
bootloader diff (`redox-bootloader-pvh.patch`) that builds the standalone `dom0`
kernel shim (`redox-pvh-2`) packaged in `qubes-kernel-redox-pvh-29bc072-1.noarch.rpm`
and `redox-pvh-loader-29bc072.tar`.

1. **Upstream `bootloader` base commit:** `f3d9261`
2. **Drop 2 target commit:** `29bc072`
3. **Target & files added (11 files, 1071 insertions):** builds target `x86_64-xen-pvh`, adding PVH entry (`asm/x86_64-xen-pvh/boot.S`), linker script (`linkers/x86_64-xen-pvh.ld`), Makefile fragment (`mk/x86_64-xen-pvh.mk`), and Xen PVH backend (`src/os/xen_pvh/{mod,console,disk,xen,panic,macros}.rs`, refusing oversized XenStore replies and ending grants cleanly when the backend releases them).
4. **Reproducible output hashes:**
   4a. `vmlinuz` (`bootloader-pvh.elf`): `221,112` bytes, SHA-256 `1f4e44fbd1e37675845bf17f3f07882eecd497355c7184dd2196ec84454d5ca4`.
   4b. `initramfs` (`4,096` zero bytes expected by Qubes `dom0` PVH loader layout): SHA-256 `ad7facb2586fc6e966c004d7d1d16b024f5805ff7cb47c7a85dabd8b48892ca7`.

Apply against the clean upstream `bootloader` base commit:

    git apply redox-bootloader-pvh.patch
