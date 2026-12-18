#!/bin/bash
set -euo pipefail

if [ "$#" -lt 2 ] || [ "$#" -gt 3 ]; then
    echo "usage: $0 <bootloader-pvh.elf> <out_dir> [expected_elf_sha256]" >&2
    exit 2
fi

PVH_ELF="$1"
OUT="$2"
EXPECT_ELF_SHA="${3:-1f4e44fbd1e37675845bf17f3f07882eecd497355c7184dd2196ec84454d5ca4}"
ZERO_INIT_SHA="ad7facb2586fc6e966c004d7d1d16b024f5805ff7cb47c7a85dabd8b48892ca7"
H="$(cd "$(dirname "$0")" && pwd)"

[ -f "$PVH_ELF" ] || { echo "error: missing PVH ELF: $PVH_ELF" >&2; exit 1; }
[ -f "$H/qubes-kernel-redox-pvh.spec" ] || { echo "error: missing qubes-kernel-redox-pvh.spec in $H" >&2; exit 1; }

got_sha="$(sha256sum "$PVH_ELF" | cut -d' ' -f1)"
if [ "$got_sha" != "$EXPECT_ELF_SHA" ]; then
    echo "error: PVH ELF sha256 mismatch: got=$got_sha expected=$EXPECT_ELF_SHA" >&2
    exit 1
fi

mkdir -p "$OUT"
W="$(mktemp -d "$OUT/rpmwork-pvh.XXXXXX")"
trap 'rm -rf "$W"' EXIT
mkdir -p "$W"/{SOURCES,SPECS,BUILD,RPMS,SRPMS,BUILDROOT}

install -m 0644 "$PVH_ELF" "$W/SOURCES/vmlinuz"
dd if=/dev/zero bs=4096 count=1 status=none of="$W/SOURCES/initramfs"
chmod 0644 "$W/SOURCES/initramfs"
init_sha="$(sha256sum "$W/SOURCES/initramfs" | cut -d' ' -f1)"
if [ "$init_sha" != "$ZERO_INIT_SHA" ]; then
    echo "error: initramfs sha256 mismatch: $init_sha" >&2
    exit 1
fi

cp "$H/qubes-kernel-redox-pvh.spec" "$W/SPECS/"
rpmbuild --define "_topdir $W" -bb "$W/SPECS/qubes-kernel-redox-pvh.spec"

shopt -s nullglob
rpms=("$W"/RPMS/noarch/*.rpm)
if [ "${#rpms[@]}" -ne 1 ]; then
    echo "error: expected 1 built RPM, found ${#rpms[@]}" >&2
    exit 1
fi
rpm_built="${rpms[0]}"

expected_list="/var/lib/qubes/vm-kernels/redox-pvh-2
/var/lib/qubes/vm-kernels/redox-pvh-2/initramfs
/var/lib/qubes/vm-kernels/redox-pvh-2/vmlinuz"

actual_list="$(rpm -qpl "$rpm_built" | LC_ALL=C sort)"
if [ "$actual_list" != "$expected_list" ]; then
    echo "error: unexpected PVH RPM file list:" >&2
    printf '%s\n' "$actual_list" >&2
    exit 1
fi

out_rpm="$OUT/$(basename "$rpm_built")"
mv "$rpm_built" "$out_rpm"
sha="$(sha256sum "$out_rpm" | cut -d' ' -f1)"
bytes="$(wc -c < "$out_rpm")"
echo "BUILT_RPM=$out_rpm"
echo "SHA256=$sha"
echo "BYTES=$bytes"
