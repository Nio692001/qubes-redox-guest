# Installing Redox OS templates on Qubes OS 4.3 (Drop 3, `0.9.0-3`)

Status: **Drop 3 (`0.9.0-3`, tag `redox-drop3`).** Fixes the three problems a tester reported on Drop 2: Paravirtualized Hardware (`PVH`) qubes no longer stall at boot on CPUs without the TSC-deadline timer, the Qubes updater now works on Redox templates, and the root disk is now 5 GiB (5120 MiB) with about 4.8 GiB free. See [RELEASE-NOTES-DROP3.md](RELEASE-NOTES-DROP3.md). Drop 2 (`0.9.0-2`) had fixed the Drop 1 Hardware-assisted Virtual Machine (`HVM`) blank-window bug, added the minimal base template (`redox-minimal`), and added optional `PVH` support via the `redox-pvh-2` `dom0` kernel shim. Follow the [Qubes forum thread](https://forum.qubes-os.org/t/freebsd-openbsd-opnsense-and-redox-os-as-qubes-4-3-guests-near-parity-with-a-linux-qube-looking-for-testers/44607) for discussion.

For advanced users who want modular overlays or from-source builds instead of premade templates, see [REDOX-GUIDE.md](REDOX-GUIDE.md).

## 1. Download and verify the repository definition and OpenPGP key

In a disposable qube (for example, `disp-download`), download `qubes-redox-guest.repo` and `RPM-GPG-KEY-qubes-redox-guest` from `https://nio692001.github.io/qubes-redox-guest/` (also included under `dom0/` in this repository), then copy them into `dom0`:

    qvm-run --pass-io disp-download 'cat RPM-GPG-KEY-qubes-redox-guest' | sudo tee /etc/qubes/repo-templates/keys/RPM-GPG-KEY-qubes-redox-guest >/dev/null
    qvm-run --pass-io disp-download 'cat qubes-redox-guest.repo' | sudo tee /etc/qubes/repo-templates/qubes-redox-guest.repo >/dev/null

Verify the OpenPGP key fingerprint in `dom0` against [keys.md](keys.md) and the forum post before installing anything:

    gpg --show-keys /etc/qubes/repo-templates/keys/RPM-GPG-KEY-qubes-redox-guest

Confirm primary key `68A2907FEDF3499F11AC01172B878FCC2AE93423` (User ID `Qubes BSD and Redox guests release key`) and signing subkey `983BF3F363E1F669CF4A3BB3194A4118655619FB`. Stop if the fingerprint does not match.

## 2. Install Desktop (`redox`), Minimal (`redox-minimal`), or both

List available Drop 3 templates in the signed repository:

    qvm-template list --available --repoid=qubes-redox-guest

Install the **Desktop** template (`redox`, Orbital desktop + `orbterm-qubes` + apps):

    qvm-template install --enablerepo=qubes-redox-guest redox

Or install the **Minimal base** template (`redox-minimal`, CLI/console + Qubes/Xen agents + `qubes-pkg`, without Orbital desktop packages):

    qvm-template install --enablerepo=qubes-redox-guest redox-minimal

Both templates default to `virt_mode=hvm`, `kernel=''`, `qrexec=1`, and `gui=1`. During install, `qvm-template` runs a brief first boot under Qubes default limits and calls `qubes.PostInstall`. Since Drop 3 this service runs as root and sets the template's Qubes features (`vmexec` included), and a failing feature request is reported instead of being silent. `template.conf` and appmenus are packaged inside the template either way. If you see `qubes.PostInstall service failed`, run `qvm-run -u root --service redox qubes.PostInstall` once in `dom0` (use `redox-minimal` for the minimal template).

## 3. Configure recommended resources and launch an AppVM

Set recommended memory and timeout on the template (`redox` or `redox-minimal`) and explicitly on any AppVM created from it (Qubes AppVMs do not inherit `memory` or `qrexec_timeout` from templates):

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

*(Both `redox` and `redox-minimal` also boot and run cleanly down to `400` MiB memory if constrained.)*

On `redox-minimal`, `qvm-run` and console access work directly (`qvm-run -p <appvm> 'uname -a'`), and `qubes-gui` displays a clean Xen VGA/console window right away without waiting for Orbital. See [TESTER-GUIDE-REDOX.md](TESTER-GUIDE-REDOX.md) for verification checks.

## 4. Upgrading from Drop 1 (`0.9.0-1`) or Drop 2 (`0.9.0-2`) to Drop 3 (`0.9.0-3`)

Shut down all running Redox qubes first, then upgrade in `dom0`:

    qvm-template upgrade --enablerepo=qubes-redox-guest redox

If `qvm-template` asks for a clean replacement on your setup:

    qvm-template remove redox
    qvm-template install --enablerepo=qubes-redox-guest redox

Re-apply `memory=1024`, `maxmem=2048`, `vcpus=2`, and `qrexec_timeout=300` afterward if `qvm-template` resets template preferences.

A template installed from Drop 1 or Drop 2 very likely lacks its Qubes features, because `qubes.PostInstall` did not run as root in those drops. Installing Drop 3 fixes it. After an in-place upgrade, run this once in `dom0` for each Redox template:

    qvm-run -u root --service <template> qubes.PostInstall

The optional `PVH` loader (`qubes-kernel-redox-pvh-29bc072-1.noarch.rpm`) is unchanged from Drop 2. If you already installed it, keep it.

## 5. Optional: switching to `PVH` mode (`redox-pvh-2`, zero stubdomain)

Both `redox` and `redox-minimal` use a single disk layout that boots in either `HVM` (`kernel=''`, no `dom0` changes) or `PVH` (`kernel=redox-pvh-2`). No `PVH` disk conversion is required — your persistent `/home` volume (`xbd1`) works identically across both modes. Since Drop 3, the kernel uses a periodic local APIC tick under Xen when the CPU has no TSC-deadline timer, so `PVH` no longer stalls at boot waiting for console keypresses (tested on Intel with TSC-deadline forced off; AMD CPUs are untested).

To enable `PVH`, install the signed `dom0` kernel shim (`qubes-kernel-redox-pvh-29bc072-1.noarch.rpm`) after verifying it against the release OpenPGP key:

1. Download `qubes-kernel-redox-pvh-29bc072-1.noarch.rpm` from the `redox-drop3` GitHub Release in `disp-download`, verify `SHA256SUMS.asc`, and copy the RPM into `dom0`:

       qvm-run --pass-io disp-download 'cat qubes-kernel-redox-pvh-29bc072-1.noarch.rpm' > /tmp/qubes-kernel-redox-pvh-29bc072-1.noarch.rpm
       sudo rpm --import /etc/qubes/repo-templates/keys/RPM-GPG-KEY-qubes-redox-guest
       rpm -K /tmp/qubes-kernel-redox-pvh-29bc072-1.noarch.rpm

   Proceed only if `rpm -K` outputs `digests signatures OK`. Then install:

       sudo dnf install /tmp/qubes-kernel-redox-pvh-29bc072-1.noarch.rpm
       rm -f /tmp/qubes-kernel-redox-pvh-29bc072-1.noarch.rpm

   *(Alternative without RPM: extract `redox-pvh-loader-29bc072.tar` from the OpenPGP-verified `redox-qubes-packages-0.9.0-3.tar.gz` bundle using `sudo ./install-overlay.sh --install-pvh-dom0`, which writes `/var/lib/qubes/vm-kernels/redox-pvh-2/{vmlinuz,initramfs}`.)*

2. Switch any shut-down Redox template or AppVM to `PVH` (`PVH` does not support PCI passthrough, though Redox templates are AppVM-only):

       qvm-shutdown --wait redox-test
       qvm-prefs redox-test virt_mode pvh
       qvm-prefs redox-test kernel redox-pvh-2
       qvm-start redox-test

3. Roll back cleanly to `HVM` at any time:

       qvm-shutdown --wait redox-test
       qvm-prefs redox-test virt_mode hvm
       qvm-prefs redox-test kernel ''

## 6. Local offline RPM note (for source builders only)

Never pass `--nogpgcheck` on downloaded packages. Only use `--nogpgcheck` on RPMs you built and checksum-verified locally from source inside an offline environment:

    qvm-template install --nogpgcheck /path/to/qubes-template-redox-0.9.0-3.noarch.rpm
