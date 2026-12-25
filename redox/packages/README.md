# Redox OS Qubes 4.3 Track 2 Modular Packages (`0.9.0-3`)

This directory contains `install-overlay.sh` (identical copy of the script shipped
inside the signed `redox-qubes-packages-0.9.0-3.tar.gz` release archive, script
SHA-256 `6d6a6538ce436632255e20ec289b790b333182f282bac728ecfe1560e6b0b8d2`) and
documents all five component tarballs. The archive's own SHA-256 is listed in the
signed `SHA256SUMS` of the `redox-drop3` release.

## Component tarballs inside `redox-qubes-packages-0.9.0-3.tar.gz`

In Drop 3 the kernel and agents tarballs are new. The GUI, USB and PVH-loader
tarballs are Drop 2's, byte for byte.

| Archive | Size / role | Contents |
|---|---|---|
| `qubes-redox-kernel-9592d2fa.tar` | Guest kernel (`9592d2fa4`) | Patched Xen HVM/PVH `kernel`, `kernel.all`, and `initfs` under `usr/lib/boot/` |
| `qubes-redox-agents-c78c8da7.tar` | Core Xen & Qubes agents (`c78c8da76`) | `xen-*`, `qrexec-*`, `qubes-vmexec`, `qubes-update-agent`, `qubesdb-agent`, `qfile-*`, `qubes-audio`, `qubes-pkg`, init units, and Qubes RPC handlers |
| `qubes-redox-gui-f8ce40b5.tar` | Qubes GUI wrappers (`f8ce40b5`, unchanged) | `qubes-gui`, `qubes-gui-session`, `qubes-startapp`, `etc/qubes-rpc/qubes.StartApp`, `orbital-qubes`, `orbterm-qubes`, init units, desktop files |
| `qubes-redox-usb-4e6caaca.tar` | Experimental USB stack (`4e6caaca`, unchanged) | Group A hardened `xhcid`, `usbhubd`, `usbscsid`, `usbhidd`, `qubes-usb-import`, `qubes-detach-pci`, `etc/qubes-rpc/qubes.USBAttach` |
| `redox-pvh-loader-29bc072.tar` | Optional `dom0` PVH shim (`29bc072`, unchanged) | `var/lib/qubes/vm-kernels/redox-pvh-2/{vmlinuz,initramfs}` |

## Quick usage

Verify the release signature first in `dom0` or a clean staging qube using
`RPM-GPG-KEY-qubes-redox-guest`, extract `redox-qubes-packages-0.9.0-3.tar.gz`,
verify internal checksums, and apply selected overlays to a mounted RedoxFS root:

    gpg --verify redox-qubes-packages-0.9.0-3.tar.gz.asc redox-qubes-packages-0.9.0-3.tar.gz
    tar -xzf redox-qubes-packages-0.9.0-3.tar.gz
    cd redox-qubes-packages-0.9.0-3
    sha256sum -c SHA256SUMS
    ./install-overlay.sh --dry-run
    ./install-overlay.sh --root /mnt/redoxfs --components kernel,agents,gui,usb

To install the optional `redox-pvh-2` loader into `dom0` from the tarball (as an
alternative to installing `qubes-kernel-redox-pvh-29bc072-1.noarch.rpm`), verify
the tarball OpenPGP signature first and run:

    ./install-overlay.sh --dry-run --install-pvh-dom0
    sudo ./install-overlay.sh --install-pvh-dom0
