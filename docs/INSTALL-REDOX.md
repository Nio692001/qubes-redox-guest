# Installing the Redox OS template (Qubes OS 4.3, Drop 1)

Status: **Pre-publication Drop 1 staging.** Repository files and public key are staged (`Nio692001/qubes-redox-guest`); live repository URL becomes active once signed assets are pushed alongside the [Qubes forum thread](https://forum.qubes-os.org/t/freebsd-openbsd-opnsense-and-redox-os-as-qubes-4-3-guests-near-parity-with-a-linux-qube-looking-for-testers/44607).

These commands run in dom0. They install one signed template repository configuration, one OpenPGP key, and the `redox` HVM template package; nothing else in dom0 is modified.

## 1. Download and verify the repository definition and OpenPGP key

In a disposable qube (for example, `disp-download`), download the repository file (`qubes-redox-guest.repo`) and release public key (`RPM-GPG-KEY-qubes-redox-guest`) from `https://nio692001.github.io/qubes-redox-guest/` (also included in `dom0/` in this source tree):

1. Copy both files into dom0 from the disposable qube using standard `qvm-run --pass-io`:

       qvm-run --pass-io disp-download 'cat RPM-GPG-KEY-qubes-redox-guest' | sudo tee /etc/qubes/repo-templates/keys/RPM-GPG-KEY-qubes-redox-guest >/dev/null
       qvm-run --pass-io disp-download 'cat qubes-redox-guest.repo' | sudo tee /etc/qubes/repo-templates/qubes-redox-guest.repo >/dev/null

2. Verify the OpenPGP key fingerprint in dom0 against [keys.md](keys.md) and the forum announcement before installing:

       gpg --show-keys /etc/qubes/repo-templates/keys/RPM-GPG-KEY-qubes-redox-guest

   It must show primary key `68A2907FEDF3499F11AC01172B878FCC2AE93423` (User ID `Qubes BSD and Redox guests release key`) and signing subkey `983BF3F363E1F669CF4A3BB3194A4118655619FB`. Stop if the fingerprint does not match the forum post.

## 2. Install the template

    qvm-template list --available --repoid=qubes-redox-guest
    qvm-template install redox

The package installs a template named `redox` in Hardware-assisted Virtual Machine (HVM) mode with an empty `kernel` preference.

During installation, `qvm-template` boots the template briefly under Qubes default limits (`memory` and `qrexec_timeout`) to query initial features. If you see `qubes.PostInstall service failed`, that message is harmless on slow storage because the template configuration (`virt-mode=hvm`, `kernel=`, `qrexec=1`, `gui=1`, desktop menu entries) is already packaged in `template.conf` and whitelists.

## 3. Set recommended HVM preferences

Give the template enough memory and boot timeout before creating AppVMs from it:

    qvm-prefs redox memory 1024
    qvm-prefs redox maxmem 2048
    qvm-prefs redox vcpus 2
    qvm-prefs redox qrexec_timeout 300

Ensure `maxmem` is greater than `memory` (or leave `maxmem` >= `1024`) if you want Qubes memory balancing (`xen-balloon` / `meminfo-writer`) active.

## 4. Create and test an AppVM

Because Qubes AppVMs do not automatically inherit `memory` and `qrexec_timeout` from the template, set those preferences on the AppVM too:

    qvm-create --class AppVM --template redox --label green redox-test
    qvm-prefs redox-test memory 1024
    qvm-prefs redox-test maxmem 2048
    qvm-prefs redox-test vcpus 2
    qvm-prefs redox-test qrexec_timeout 300
    qvm-start redox-test
    qvm-run redox-test /usr/bin/orbterm-qubes

See [TESTER-GUIDE-REDOX.md](TESTER-GUIDE-REDOX.md) for the full set of checks and known limitations.

## 5. Local signed/unsigned RPM note (for builders only)

If you built `qubes-template-redox-0.9.0-1.noarch.rpm` locally from source for isolated offline testing before repo publication, verify the build checksum first and run:

    qvm-template install --nogpgcheck /path/to/qubes-template-redox-0.9.0-1.noarch.rpm

Never use `--nogpgcheck` with files downloaded from the internet.
