#!/bin/bash
set -euo pipefail

if [ "$#" -lt 5 ] || [ "$#" -gt 6 ]; then
    echo "usage: $0 <spec> <template_name> <payload_dir> <raw_or_gz_image> <out_dir> [expected_raw_sha256]" >&2
    exit 2
fi

SPEC="$1"
TMPL="$2"
PAYLOAD_DIR="$3"
RAW_OR_GZ="$4"
OUT="$5"
EXPECT_RAW_SHA="${6:-${EXPECT_RAW_SHA:-}}"

for f in "$SPEC" "$RAW_OR_GZ"; do
    if [ ! -f "$f" ]; then
        echo "error: missing input file: $f" >&2
        exit 1
    fi
done
if [ ! -d "$PAYLOAD_DIR" ]; then
    echo "error: missing payload dir: $PAYLOAD_DIR" >&2
    exit 1
fi

mkdir -p "$OUT"
W="$(mktemp -d "$OUT/rpmwork.XXXXXX")"
trap 'rm -rf "$W"' EXIT
mkdir -p "$W"/{SOURCES,SPECS,BUILD,RPMS,SRPMS,BUILDROOT}

case "$RAW_OR_GZ" in
    *.gz)
        # Keep the image sparse: the Drop 3 root is 5 GiB, mostly unused, and tar --sparse
        # only skips real holes.
        gzip -dc "$RAW_OR_GZ" | cp --sparse=always /dev/stdin "$W/root.img"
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

for pf in template.conf whitelisted-appmenus.list vm-whitelisted-appmenus.list netvm-whitelisted-appmenus.list; do
    [ -f "$PAYLOAD_DIR/$pf" ] || { echo "error: missing $PAYLOAD_DIR/$pf" >&2; exit 1; }
    cp "$PAYLOAD_DIR/$pf" "$W/SOURCES/"
done
cp "$SPEC" "$W/SPECS/template.spec"

rpmbuild --define "_topdir $W" -bb "$W/SPECS/template.spec"

shopt -s nullglob
rpms=("$W"/RPMS/noarch/*.rpm)
if [ "${#rpms[@]}" -ne 1 ]; then
    echo "error: expected 1 built RPM, found ${#rpms[@]}" >&2
    exit 1
fi
rpm_built="${rpms[0]}"

expected_list="/var/lib/qubes/vm-templates/$TMPL
/var/lib/qubes/vm-templates/$TMPL/netvm-whitelisted-appmenus.list
/var/lib/qubes/vm-templates/$TMPL/root.img.part.00
/var/lib/qubes/vm-templates/$TMPL/template.conf
/var/lib/qubes/vm-templates/$TMPL/vm-whitelisted-appmenus.list
/var/lib/qubes/vm-templates/$TMPL/whitelisted-appmenus.list"

actual_list="$(rpm -qpl "$rpm_built" | LC_ALL=C sort)"
if [ "$actual_list" != "$expected_list" ]; then
    echo "error: unexpected RPM file list for $TMPL:" >&2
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
