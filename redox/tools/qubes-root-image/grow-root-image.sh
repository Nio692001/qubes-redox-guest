#!/bin/bash
# grow-root-image.sh IMG [SIZE_MIB]
# Grows a Redox Qubes root image in place to SIZE_MIB (decimal, 1..1048576; default 5120,
# the root size Qubes gives the template), so the template has room for packages without
# any resizing at boot:
# 1. refuse anything but a regular file (no symlinks), and check the layout first
# (layout.py: GPT, partitions 1-3 in order and not overlapping, BIOS boot, EFI,
# REDOX last) before anything changes;
# 2. extend the file (sparse), never shrinking it (exact byte compare);
# 3. move the GPT backup header to the new end, extend partition 3 to the last usable
# sector and verify both GPT headers (sfdisk --verify, gptcheck.py);
# 4. grow RedoxFS offline to fill partition 3 (redoxfs-resize ... max).
# Run it on a disposable copy. Needs root (losetup), sfdisk, python3 and the host
# redoxfs-resize tool.
set -euo pipefail
IMG=${1:?image}; SIZE=${2:-5120}
here=$(cd "$(dirname "$0")" && pwd)
[[ $SIZE =~ ^[0-9]{1,7}$ ]] || { echo "FAIL grow: size must be whole MiB, 1..1048576" >&2; exit 2; }
WANT=$((10#$SIZE))
[ "$WANT" -ge 1 ] && [ "$WANT" -le 1048576 ] || { echo "FAIL grow: size $WANT MiB out of range 1..1048576" >&2; exit 2; }
[ -f "$IMG" ] && [ ! -L "$IMG" ] || { echo "FAIL grow: $IMG is not a regular file (symlinks refused)" >&2; exit 2; }
cur=$(stat -c %s -- "$IMG"); want=$(( WANT * 1048576 ))
[ "$want" -ge "$cur" ] || { echo "FAIL grow: $IMG is $cur bytes, will not shrink to $want" >&2; exit 1; }
sfdisk --json "$IMG" | python3 -I "$here/layout.py"
L=""
cleanup() { if [ -n "$L" ]; then losetup -d "$L" 2>/dev/null || true; fi; }
trap cleanup EXIT
truncate -s "$want" -- "$IMG"
sfdisk -q --relocate gpt-bak-std "$IMG"
echo ', +' | sfdisk -q --no-reread --no-tell-kernel -N 3 "$IMG"
sfdisk --verify "$IMG" >/dev/null
python3 -I "$here/gptcheck.py" "$IMG"
sfdisk --json "$IMG" | python3 -I "$here/layout.py"
L=$(losetup -fP --show "$IMG")
redoxfs-resize "${L}p3" max
losetup -d "$L"
# The kernel detaches lazily; make sure the device is gone before reporting success.
for i in $(seq 20); do losetup "$L" >/dev/null 2>&1 || break; sleep 0.25; done
if losetup "$L" >/dev/null 2>&1; then echo "FAIL grow: $L still attached" >&2; exit 1; fi
L=""
echo "PASS grow: $IMG $cur -> $want bytes"
