# qubes-template-redox: Redox OS desktop template for Qubes OS 4.3 (Drop 2)
%define template_name redox
%define dest /var/lib/qubes/vm-templates/%{template_name}
%define __os_install_post %{nil}
%define _binary_payload w19T0.zstdio

Name:           qubes-template-redox
Version:        0.9.0
Release:        3
Summary:        Redox OS desktop template for Qubes OS 4.3 (Drop 2)
License:        MIT
URL:            https://github.com/Nio692001/qubes-redox-guest
BuildArch:      noarch
Source0:        root.img.tar
Source1:        template.conf
Source2:        whitelisted-appmenus.list
Source3:        vm-whitelisted-appmenus.list
Source4:        netvm-whitelisted-appmenus.list

%description
Redox OS desktop application qube template for Qubes OS 4.3 (Drop 2).
Supports dual-mode boot in Hardware-assisted Virtual Machine (HVM,
default with embedded BIOS bootloader) or Paravirtualized Hardware (PVH,
with qubes-kernel-redox-pvh / redox-pvh-2). Includes built-in Qubes
agents, GUI agent with HVM display.qubes handoff and root-only 0600
provider socket, Orbital desktop packages, orbterm-qubes, xen-blkfront,
xen-netfront, and experimental Qubes USB import support.
Not part of Qubes OS or Redox OS.

%install
rm -rf %{buildroot}
mkdir -p %{buildroot}%{dest}
split -d -b 1G %{SOURCE0} %{buildroot}%{dest}/root.img.part.
install -m 644 %{SOURCE1} %{SOURCE2} %{SOURCE3} %{SOURCE4} %{buildroot}%{dest}/

%files
%dir %{dest}
%{dest}/root.img.part.*
%{dest}/template.conf
%{dest}/whitelisted-appmenus.list
%{dest}/vm-whitelisted-appmenus.list
%{dest}/netvm-whitelisted-appmenus.list

%changelog
* Thu Dec 24 2026 Qubes Redox Guest Maintainers <qubes-redox-guest@users.noreply.invalid> - 0.9.0-3
- Fix PVH boot stalling until console keypresses on CPUs without TSC-deadline: periodic local APIC tick calibrated against the Xen clock (kernel 26e51aa6)
- Answer the Qubes updater natively (qubes-update-agent): update apps installed from a repository; system packages still come with a new template
- Ship a 5 GiB root disk (about 4.8 GiB free) instead of 512 MiB

* Thu Dec 17 2026 Qubes Redox Guest Maintainers <qubes-redox-guest@users.noreply.invalid> - 0.9.0-2
- Bake upstream Orbital desktop packages (orbital, orbdata, orbterm, orbutils and dependencies) into the template image
- Fix HVM display handoff in qubes-gui (register display.qubes as regular display, pre-bind 0600 provider socket before ready, gate wait on listener readiness, clarify console fallback wording)
- Sync /etc/qubes-rpc/qubes.StartApp with updated qubes-startapp binary and remove test-only RPC
- Fix orbterm-qubes EINTR handling, monotonic-timer silent child-exit detection, non-blocking PTY write backpressure, and PTY setup/resize retries

* Wed Dec 16 2026 Qubes Redox Guest Maintainers <qubes-redox-guest@users.noreply.invalid> - 0.9.0-1
- Initial Qubes OS 4.3 Redox OS template package (Drop 1)
