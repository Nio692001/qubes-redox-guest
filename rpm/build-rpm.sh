#!/bin/bash
set -euo pipefail

if [ "$#" -lt 2 ] || [ "$#" -gt 3 ]; then
    echo "usage: $0 <raw_or_gz_image> <out_dir> [expected_raw_sha256]" >&2
    exit 2
fi

RAW_OR_GZ="$1"
OUT="$2"
EXPECT_RAW_SHA="${3:-${EXPECT_RAW_SHA:-}}"
H="$(cd "$(dirname "$0")" && pwd)"

if [ ! -f "$RAW_OR_GZ" ]; then
    echo "error: missing input image: $RAW_OR_GZ" >&2
    exit 1
fi

mkdir -p "$OUT"
W="$(mktemp -d "$OUT/rpmwork.XXXXXX")"
trap 'rm -rf "$W"' EXIT
mkdir -p "$W"/{SOURCES,SPECS,BUILD,RPMS,SRPMS,BUILDROOT}

case "$RAW_OR_GZ" in
    *.gz)
        gzip -dc "$RAW_OR_GZ" > "$W/root.img"
        ;;
    *)
        ln "$RAW_OR_GZ" "$W/root.img" 2>/dev/null || cp --sparse=always "$RAW_OR_GZ" "$W/root.img"
        ;;
esac

if [ -n "$EXPECT_RAW_SHA" ]; then
    got_sha="$(sha256sum "$W/root.img" | cut -d' ' -f1)"
    if [ "$got_sha" != "$EXPECT_RAW_SHA" ]; then
        echo "error: raw sha256 mismatch: got=$got_sha expected=$EXPECT_RAW_SHA" >&2
        exit 1
    fi
fi

( cd "$W" && tar --sparse --format=gnu -cf SOURCES/root.img.tar root.img )
rm -f "$W/root.img"

cp "$H"/payload-extra/* "$W/SOURCES/"
cp "$H/qubes-template-redox.spec" "$W/SPECS/"

rpmbuild --define "_topdir $W" -bb "$W/SPECS/qubes-template-redox.spec"

shopt -s nullglob
rpms=("$W"/RPMS/noarch/*.rpm)
if [ "${#rpms[@]}" -ne 1 ]; then
    echo "error: expected 1 built RPM, found ${#rpms[@]}" >&2
    exit 1
fi
rpm_built="${rpms[0]}"

expected_list="/var/lib/qubes/vm-templates/redox
/var/lib/qubes/vm-templates/redox/netvm-whitelisted-appmenus.list
/var/lib/qubes/vm-templates/redox/root.img.part.00
/var/lib/qubes/vm-templates/redox/template.conf
/var/lib/qubes/vm-templates/redox/vm-whitelisted-appmenus.list
/var/lib/qubes/vm-templates/redox/whitelisted-appmenus.list"

actual_list="$(rpm -qpl "$rpm_built" | LC_ALL=C sort)"
if [ "$actual_list" != "$expected_list" ]; then
    echo "error: unexpected RPM file list:" >&2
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
