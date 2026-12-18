# Redox OS Qubes 4.3 Track 2 Modular Packages (`0.9.0-2`)

This directory contains `install-overlay.sh` (identical copy of the script shipped
inside the signed `redox-qubes-packages-0.9.0-2.tar.gz` release archive,
SHA-256 `e09b6cc8c0027cb85e3e5372b8e0d0d4ec5e00d4125915f1cfc3b663064274a3`) and
documents all five component tarballs.

## Component tarballs inside `redox-qubes-packages-0.9.0-2.tar.gz`

| Archive | Size / role | Contents |
|---|---|---|
| `qubes-redox-kernel-80e18e9f.tar` | Guest kernel (`80e18e9f`) | Patched Xen HVM/PVH `kernel`, `kernel.all`, and `initfs` under `usr/lib/boot/` |
| `qubes-redox-agents-f8ce40b5.tar` | Core Xen & Qubes agents (`f8ce40b5`) | `xen-*`, `qrexec-*`, `qubesdb-agent`, `qfile-*`, `qubes-audio`, `qubes-pkg`, init units, and Qubes RPC handlers |
| `qubes-redox-gui-f8ce40b5.tar` | Qubes GUI wrappers (`f8ce40b5`) | `qubes-gui`, `qubes-gui-session`, `qubes-startapp`, `etc/qubes-rpc/qubes.StartApp`, `orbital-qubes`, `orbterm-qubes`, init units, desktop files |
| `qubes-redox-usb-4e6caaca.tar` | Experimental USB stack (`4e6caaca`) | Group A hardened `xhcid`, `usbhubd`, `usbscsid`, `usbhidd`, `qubes-usb-import`, `qubes-detach-pci`, `etc/qubes-rpc/qubes.USBAttach` |
| `redox-pvh-loader-29bc072.tar` | Optional `dom0` PVH shim (`29bc072`) | `var/lib/qubes/vm-kernels/redox-pvh-2/{vmlinuz,initramfs}` |

## Quick usage

Verify the release signature first in `dom0` or a clean staging qube using
`RPM-GPG-KEY-qubes-redox-guest`, extract `redox-qubes-packages-0.9.0-2.tar.gz`,
verify internal checksums, and apply selected overlays to a mounted RedoxFS root:

    gpg --verify redox-qubes-packages-0.9.0-2.tar.gz.asc redox-qubes-packages-0.9.0-2.tar.gz
    tar -xzf redox-qubes-packages-0.9.0-2.tar.gz
    cd redox-qubes-packages-0.9.0-2
    sha256sum -c SHA256SUMS
    ./install-overlay.sh --dry-run
    ./install-overlay.sh --root /mnt/redoxfs --components kernel,agents,gui,usb

To install the optional `redox-pvh-2` loader into `dom0` from the tarball (as an
alternative to installing `qubes-kernel-redox-pvh-29bc072-1.noarch.rpm`), verify
the tarball OpenPGP signature first and run:

    ./install-overlay.sh --dry-run --install-pvh-dom0
    sudo ./install-overlay.sh --install-pvh-dom0
