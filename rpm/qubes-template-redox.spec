# qubes-template-redox: Redox OS tester template for Qubes OS 4.3 (Drop 1)
%define template_name redox
%define dest /var/lib/qubes/vm-templates/%{template_name}
%define __os_install_post %{nil}
%define _binary_payload w19T0.zstdio

Name:           qubes-template-redox
Version:        0.9.0
Release:        1
Summary:        Redox OS template for Qubes OS 4.3 (tester drop 1)
License:        MIT
URL:            https://github.com/Nio692001/qubes-redox-guest
BuildArch:      noarch
Source0:        root.img.tar
Source1:        template.conf
Source2:        whitelisted-appmenus.list
Source3:        vm-whitelisted-appmenus.list
Source4:        netvm-whitelisted-appmenus.list

%description
Redox OS desktop application qube template for Qubes OS 4.3 (Drop 1).
Boots in Hardware-assisted Virtual Machine (HVM) mode with no Linux kernel,
built-in Qubes agents, GUI agent, Orbital desktop terminal, xen-blkfront,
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
* Wed Dec 16 2026 Qubes Redox Guest Maintainers <qubes-redox-guest@users.noreply.invalid> - 0.9.0-1
- Initial Qubes OS 4.3 Redox OS template package (Drop 1)
