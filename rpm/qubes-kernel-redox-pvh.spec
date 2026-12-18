# qubes-kernel-redox-pvh: Redox OS PVH bootloader kernel shim for Qubes OS 4.3 dom0 (Drop 2)
%define kver redox-pvh-2
%define dest /var/lib/qubes/vm-kernels/%{kver}
%define __os_install_post %{nil}
%define _binary_payload w19T0.zstdio

Name:           qubes-kernel-redox-pvh
Version:        29bc072
Release:        1
Summary:        Redox OS PVH bootloader kernel shim for Qubes OS 4.3 dom0
License:        MIT
URL:            https://github.com/Nio692001/qubes-redox-guest
BuildArch:      noarch
Source0:        vmlinuz
Source1:        initramfs

%description
Reviewed reproducible Redox OS Paravirtualized Hardware (PVH) dom0
kernel shim (bootloader revision 29bc072) installed under
/var/lib/qubes/vm-kernels/redox-pvh-2 for booting Redox OS templates
and AppVMs without a QEMU stubdomain.
Not part of Qubes OS or Redox OS.

%install
rm -rf %{buildroot}
mkdir -p %{buildroot}%{dest}
install -m 0644 %{SOURCE0} %{buildroot}%{dest}/vmlinuz
install -m 0644 %{SOURCE1} %{buildroot}%{dest}/initramfs

%files
%dir %attr(0755,root,root) %{dest}
%attr(0644,root,root) %{dest}/vmlinuz
%attr(0644,root,root) %{dest}/initramfs

%changelog
* Thu Dec 17 2026 Qubes Redox Guest Maintainers <qubes-redox-guest@users.noreply.invalid> - 29bc072-1
- Package reproducible Redox PVH bootloader shim 29bc072 (/var/lib/qubes/vm-kernels/redox-pvh-2)
