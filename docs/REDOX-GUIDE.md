# Redox OS Track 2 Guide: Modular Packages & Self-Deployment (Qubes OS 4.3)

This guide is **Track 2** for advanced users and builders who want to inspect, rebuild from source, or install modular Xen/Qubes Redox guest components onto their own Redox OS image without relying solely on premade template RPMs.

For normal end-user template installation, use Track 1 in [INSTALL-REDOX.md](INSTALL-REDOX.md).

## 1. Track 1 vs. Track 2 summary

| Track | Artifacts | Intended user |
|---|---|---|
| Track 1A (Desktop RPM) | `qubes-template-redox-0.9.0-2.noarch.rpm` | Premade HVM/PVH AppVM template with Orbital (`orbital`, `orbdata`, `orbterm`, `orbutils`) pre-installed |
| Track 1B (Minimal RPM) | `qubes-template-redox-minimal-0.9.0-2.noarch.rpm` | Compact HVM/PVH base template with Xen/Qubes agents and `qubes-pkg`, without Orbital |
| Track 1C (PVH shim RPM) | `qubes-kernel-redox-pvh-29bc072-1.noarch.rpm` | Optional `dom0` kernel package installing `/var/lib/qubes/vm-kernels/redox-pvh-2/{vmlinuz,initramfs}` |
| Track 2 (Modular & source) | `redox-qubes-packages-0.9.0-2.tar.gz` + source patches in `redox/` + `rpm/` specs | Component-by-component overlay installation (`kernel`, `agents`, `gui`, `usb`, `pvh`), custom image assembly, and RPM rebuilding |

## 2. Option A — Install signed Track 2 modular packages (`redox-qubes-packages-0.9.0-2.tar.gz`)

The signed archive `redox-qubes-packages-0.9.0-2.tar.gz` splits the Qubes OS 4.3 guest runtime and optional `PVH` loader into five deterministic `.tar` overlays with zero symbolic links and zero test/debug RPC handlers (`install-overlay.sh` verifies `SHA256SUMS` and rejects path traversal or symlinks/hardlinks before extracting):

| Component flag | Archive inside bundle | Target contents |
|---|---|---|
| `kernel` | `qubes-redox-kernel-80e18e9f.tar` | `usr/lib/boot/{kernel,kernel.all,initfs}` |
| `agents` | `qubes-redox-agents-f8ce40b5.tar` | Xen frontends (`xen-*`), `netstack` init service, `qrexec-agent`, `qubesdb-agent`, `qfile`, `qubes-audio`, `qubes-pkg`, Qubes RPC handlers, init scripts |
| `gui` | `qubes-redox-gui-f8ce40b5.tar` | `qubes-gui`, `qubes-gui-session`, `qubes-startapp`, `etc/qubes-rpc/qubes.StartApp`, `orbital-qubes`, `orbterm-qubes`, desktop files |
| `usb` | `qubes-redox-usb-4e6caaca.tar` | Group A hardened `xhcid`, `usbhubd`, `usbscsid`, `usbhidd`, `qubes-usb-import`, `qubes-detach-pci`, `etc/qubes-rpc/qubes.USBAttach` |
| `pvh` | `redox-pvh-loader-29bc072.tar` | `var/lib/qubes/vm-kernels/redox-pvh-2/{vmlinuz,initramfs}` (for `dom0`) |

### Step 2a: Verify OpenPGP signature before unpacking

Download `redox-qubes-packages-0.9.0-2.tar.gz`, `redox-qubes-packages-0.9.0-2.tar.gz.asc`, `SHA256SUMS`, `SHA256SUMS.asc`, and `RPM-GPG-KEY-qubes-redox-guest` from the `redox-drop2` release. Verify key fingerprint `68A2907FEDF3499F11AC01172B878FCC2AE93423` (see [keys.md](keys.md)) in an offline GPG keyring:

    GNUPGHOME=$(mktemp -d)
    gpg --batch --import RPM-GPG-KEY-qubes-redox-guest
    gpg --batch --verify SHA256SUMS.asc SHA256SUMS
    sha256sum -c --ignore-missing SHA256SUMS
    gpg --batch --verify redox-qubes-packages-0.9.0-2.tar.gz.asc redox-qubes-packages-0.9.0-2.tar.gz

### Step 2b: Apply guest components to a mounted RedoxFS image

Mount the RedoxFS root partition (`partition 3` on a GPT Redox image) via `redoxfs` on your Linux build system (say `/mnt/redoxfs`), verify `SHA256SUMS` and tar member safety with `--dry-run`, then apply chosen components:

    tar -xzf redox-qubes-packages-0.9.0-2.tar.gz
    cd redox-qubes-packages-0.9.0-2
    ./install-overlay.sh --dry-run
    ./install-overlay.sh --root /mnt/redoxfs --components kernel,agents,gui,usb

If you also want optional `PVH` boot in `dom0` without installing the `dom0` RPM, verify the signature in `dom0` (or verify `SHA256SUMS` inside an offline staging step first) and run:

    ./install-overlay.sh --dry-run --install-pvh-dom0
    sudo ./install-overlay.sh --install-pvh-dom0

Finally, install the HVM BIOS bootloader (`f586775`) into the GPT BIOS boot partition (sectors `0` and `34..585`) if building an HVM image after unmounting `redoxfs`, and ensure `vm-whitelisted-appmenus.list` / `template.conf` match `rpm/payload-extra/` or `rpm/payload-extra-minimal/`.

## 3. Option B — Rebuild every component from source (`redox/` + `rpm/`)

Pinned revisions and clean diffs live in `redox/`:

1. **Redox kernel (`80e18e9f`):** checkout upstream base commit `73e92b4a7b6d19c68e97355e882ae66c0ca10e08`, apply `redox/kernel/redox-xen-hvm.patch`, and build for `x86_64-unknown-none` / Redox kernel target.
2. **Guest agents & USB Group A (`f8ce40b5`):** checkout Redox base `8ad1aefd3fc88a2446793a449320a90c0ef9a70f`, apply `redox/usb/redox-usb-group-a.patch`, copy all 14 crate trees from `redox/drivers/xen/` into `drivers/xen/` (and `drivers/storage/` / `drivers/usb/` crates as laid out), and compile with `cargo build --release --target x86_64-unknown-redox`. Copy `qubes-startapp` to both `/usr/bin/qubes-startapp` and `/etc/qubes-rpc/qubes.StartApp`.
3. **Orbterm Qubes terminal (`e31ecbc4`):** checkout `orbterm` `5cc7a2d8a50c3aeae4196a7b5661b566da7bd9f`, apply `redox/orbterm/redox-orbterm-qubes.patch`, build for `x86_64-unknown-redox`, and install as `/usr/bin/orbterm-qubes`.
4. **Optional `PVH` bootloader shim (`29bc072`):** checkout `bootloader` `f3d9261`, apply `redox/bootloader-pvh/redox-bootloader-pvh.patch`, build target `x86_64-xen-pvh` (`bootloader-pvh.elf`, `221,112` bytes, SHA-256 `1f4e44fb...`).
5. **Assemble template RPMs locally (`rpm/`):**

       # Desktop template RPM
       ./rpm/build-template-rpm.sh \
           rpm/qubes-template-redox.spec redox rpm/payload-extra \
           /path/to/desktop-root.img.gz /path/to/out

       # Minimal template RPM
       ./rpm/build-template-rpm.sh \
           rpm/qubes-template-redox-minimal.spec redox-minimal rpm/payload-extra-minimal \
           /path/to/minimal-root.img.gz /path/to/out

       # Optional dom0 PVH kernel shim RPM
       ./rpm/build-pvh-rpm.sh /path/to/bootloader-pvh.elf /path/to/out

Install locally rebuilt RPMs in `dom0` only after verifying your local SHA-256 sums (never use `--nogpgcheck` on untrusted or downloaded files).

## 4. Adding upstream packages with `qubes-pkg`

On `redox-minimal` (or `redox`), Qubes routes package downloads through the Qubes updates proxy (`127.0.0.1:8082` -> `qubes-updates-proxy-forwarder`). Core OS/Xen components (`base`, `bootloader`, `initfs`, `kernel`, `pkgutils`, `redoxfs`, `relibc`) are listed under `[protected]` in `/etc/pkg/packages.toml` so `qubes-pkg` will not accidentally overwrite Qubes/Xen kernel or `relibc` bits.

For example, inside a `redox-minimal` template (with `memory >= 1024` and the Qubes updates proxy active), `qubes-pkg` can fetch upstream non-system userland applications cleanly into the `296 MiB` free space on `/`, while core Xen/Qubes driver and kernel upgrades continue to ship through `qvm-template upgrade`:

    qubes-pkg install <package>

(Note: if adding Orbital onto a minimal template manually with `qubes-pkg install orbital orbdata orbterm orbutils`, restart the qube afterward so `31_qubes-gui-session.service` starts `orbital-qubes` automatically on the next boot; note that while non-system package fetch and extraction paths were verified on live Xen guests, end-to-end upgrade of `redox-minimal` via `qvm-updates-proxy` was not part of the automated pre-release matrix and community testing is welcome.)
