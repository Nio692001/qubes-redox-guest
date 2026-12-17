# Publication hygiene scan report (Redox OS Drop 1 staging)

Scan date: 2026-12-16.

Result: **0 disallowed hits** across all 144 public staging files (139 local repository, documentation, domain zero, RPM recipe, Xen/Qubes guest driver source, and patch files, plus 5 build-staging RPM packaging recipe/metadata files), with placeholder contact email allowances noted below.

## 1. Files scanned

### 1a. Local repository, documentation, domain zero, and RPM staging (`drop1-staging/`)

1. Top-level metadata and reports (`CONTRIBUTING.md`, `LICENSE`, `README.md`, `SCAN-REPORT-REDOX.md`, `SECURITY.md`) — 5 files
2. Documentation (`docs/FORUM-POST-DROP1.md`, `docs/INSTALL-REDOX.md`, `docs/PARITY-REDOX.md`, `docs/PROVENANCE-REDOX.md`, `docs/RELEASE-NOTES-DROP1.md`, `docs/TESTER-GUIDE-REDOX.md`, `docs/keys.md`) — 7 files
3. Domain zero repository definition and public key (`dom0/RPM-GPG-KEY-qubes-redox-guest`, `dom0/qubes-redox-guest.repo`) — 2 files
4. Template RPM recipe and payload metadata (`rpm/build-rpm.sh`, `rpm/qubes-template-redox.spec`, `rpm/payload-extra/*`) — 6 files
5. Scrubbed production Xen/Qubes guest crates under `redox/drivers/xen/` (`qfile`, `qrexec-agent`, `qubes-audio`, `qubes-gui`, `qubes-private`, `qubes-usb`, `qubesdb-agent`, `xen-balloon`, `xen-blkfrontd`, `xen-consoled`, `xen-control`, `xen-netfrontd`, `xen-vchan`, `xenbusd`; internal test/debug harnesses excluded) — 115 files
6. Scrubbed kernel and USB unified patches (`redox/kernel/README.md`, `redox/kernel/redox-xen-hvm.patch`, `redox/usb/README.md`, `redox/usb/redox-usb-group-a.patch`) — 4 files

### 1b. Build-staging RPM specification and payload metadata

1. `qubes-template-redox.spec`
2. `payload-extra/template.conf`
3. `payload-extra/whitelisted-appmenus.list`
4. `payload-extra/vm-whitelisted-appmenus.list`
5. `payload-extra/netvm-whitelisted-appmenus.list`

## 2. Checked classes and results

| Class | Scope checked | Allowed exceptions | Disallowed hits |
|---|---|---|---|
| Lab, build-host, and test-qube identifiers | Build hostnames, test bench identifiers, internal harness names, git mirror aliases | None | 0 |
| Internal tracker, stage, and branch names | Internal milestone tags, test job identifiers, internal branch strings, review pass IDs | None | 0 |
| Local build and staging filesystem paths | Build/staging workspace paths on development VMs | None | 0 |
| Email addresses | Real or non-placeholder email addresses | `qubes-redox-guest@users.noreply.invalid` (1 in each copy of `qubes-template-redox.spec` changelog, 1 here) | 0 |
| Credentials and key material | Private key blocks, API tokens, quoted secret assignments | None | 0 |
