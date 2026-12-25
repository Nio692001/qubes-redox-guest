#!/bin/bash
# test-image-tools.sh ORIG_IMG -- regression tests for the root-image tools, run as root on a
# build machine in an empty scratch directory. ORIG_IMG is a real 512 MiB Redox root image;
# only copies are changed. Prints PASS/FAIL per case and a SUMMARY; exit 0 only if all pass.
set -u
ORIG=${1:?original image}; T=$(cd "$(dirname "$0")" && pwd); f=0
ck() { echo "$2 $1 ${3:-}"; [ "$2" = PASS ] || f=$((f+1)); }
loops() { losetup -a | grep -c "$PWD/" || true; }
cp --sparse=always "$ORIG" a.img
bash "$T/check-root-image.sh" a.img >/dev/null 2>&1 && ck original-fails-check FAIL || ck original-fails-check PASS
bash "$T/grow-root-image.sh" a.img >/dev/null 2>&1 && ck grow PASS || ck grow FAIL
bash "$T/check-root-image.sh" a.img >/dev/null 2>&1 && ck grown-passes-check PASS || ck grown-passes-check FAIL
# A failing filesystem-size read must fail the check, not skip it.
mkdir -p mock; printf '#!/bin/bash\nfor a in "$@"; do [ "$a" = -f ] && exit 1; done\nexec /usr/bin/stat "$@"\n' > mock/stat; chmod +x mock/stat
PATH="$PWD/mock:$PATH" bash "$T/check-root-image.sh" a.img >/dev/null 2>&1 && ck stat-failure-fails FAIL || ck stat-failure-fails PASS
# Leading-zero size is decimal (05120 = 5120), out-of-range sizes refused.
bash "$T/check-root-image.sh" a.img 05120 >/dev/null 2>&1 && ck size-decimal PASS || ck size-decimal FAIL
bash "$T/grow-root-image.sh" a.img 99999999999 >/dev/null 2>&1 && ck size-range FAIL || ck size-range PASS
# Symlink to an image: refused, target unchanged.
cp --sparse=always "$ORIG" b.img; truncate -s 6G b.img; ln -s b.img link.img; s0=$(stat -c %s b.img)
bash "$T/grow-root-image.sh" link.img 5120 >/dev/null 2>&1 && ck symlink-refused FAIL || { [ "$(stat -c %s b.img)" = "$s0" ] && ck symlink-refused PASS || ck symlink-refused FAIL "target changed"; }
bash "$T/check-root-image.sh" link.img >/dev/null 2>&1 && ck check-symlink-refused FAIL || ck check-symlink-refused PASS
# Fractional shrink refused, size unchanged.
cp --sparse=always "$ORIG" c.img; truncate -s +512K c.img; s0=$(stat -c %s c.img)
bash "$T/grow-root-image.sh" c.img 512 >/dev/null 2>&1 && ck fractional-shrink FAIL || { [ "$(stat -c %s c.img)" = "$s0" ] && ck fractional-shrink PASS || ck fractional-shrink FAIL; }
# Layout: wrong partition count, wrong types, overlap (fed to layout.py directly).
truncate -s 64M d.img; printf 'label: gpt\n,16M\n,16M\n' | sfdisk -q d.img
bash "$T/grow-root-image.sh" d.img 128 >/dev/null 2>&1 && ck two-partitions FAIL || ck two-partitions PASS
J=$(sfdisk --json "$ORIG")
printf '%s' "$J" | python3 -I "$T/layout.py" >/dev/null 2>&1 && ck layout-real PASS || ck layout-real FAIL
printf '%s' "$J" | python3 -I -c 'import json,sys; t=json.load(sys.stdin); p=t["partitiontable"]["partitions"]; p[0]["type"]=p[2]["type"]; print(json.dumps(t))' | python3 -I "$T/layout.py" >/dev/null 2>&1 && ck layout-bios-type FAIL || ck layout-bios-type PASS
printf '%s' "$J" | python3 -I -c 'import json,sys; t=json.load(sys.stdin); p=t["partitiontable"]["partitions"]; p[1]["type"]=p[2]["type"]; print(json.dumps(t))' | python3 -I "$T/layout.py" >/dev/null 2>&1 && ck layout-efi-type FAIL || ck layout-efi-type PASS
printf '%s' "$J" | python3 -I -c 'import json,sys; t=json.load(sys.stdin); p=t["partitiontable"]["partitions"]; p[0]["size"]=p[1]["start"]-p[0]["start"]+10; print(json.dumps(t))' | python3 -I "$T/layout.py" >/dev/null 2>&1 && ck layout-overlap-1-2 FAIL || ck layout-overlap-1-2 PASS
# GPT: zeroed backup header; backup header pointing at the primary entry array.
cp --sparse=always a.img e.img; dd if=/dev/zero of=e.img bs=512 seek=$(( $(stat -c %s e.img)/512 - 1 )) count=1 conv=notrunc status=none
python3 -I "$T/gptcheck.py" e.img >/dev/null 2>&1 && ck gpt-zeroed-backup FAIL || ck gpt-zeroed-backup PASS
cp --sparse=always a.img g.img
python3 -I - g.img <<'PY'
import struct, sys, zlib
f = open(sys.argv[1], "r+b"); f.seek(0, 2); last = f.tell() // 512 - 1
f.seek(last * 512); h = bytearray(f.read(512)); size = struct.unpack_from("<I", h, 12)[0]
struct.pack_into("<Q", h, 72, 2)            # entries at the primary array
h[16:20] = b"\0\0\0\0"; struct.pack_into("<I", h, 16, zlib.crc32(bytes(h[:size])))
f.seek(last * 512); f.write(h)
f.seek((last - 32) * 512); f.write(b"\xff" * 512)   # damage the real backup array
PY
python3 -I "$T/gptcheck.py" g.img >/dev/null 2>&1 && ck gpt-backup-points-at-primary FAIL || ck gpt-backup-points-at-primary PASS
python3 -I "$T/gptcheck.py" a.img >/dev/null 2>&1 && ck gpt-real PASS || ck gpt-real FAIL
# Setup failures and a stuck filesystem process: nonzero exit, bounded time, nothing left.
mkdir -p m1 m2 m3
printf '#!/bin/bash\nexit 1\n' > m1/mktemp; printf '#!/bin/bash\nexit 1\n' > m2/losetup
printf '#!/bin/bash\ntrap "" TERM\nsleep 600\n' > m3/redoxfs; chmod +x m1/* m2/* m3/*
PATH="$PWD/m1:$PATH" timeout 60 bash "$T/check-root-image.sh" a.img >/dev/null 2>&1; rc=$?
[ $rc != 0 ] && [ $rc != 124 ] && ck mktemp-failure-fails PASS || ck mktemp-failure-fails FAIL "rc=$rc"
PATH="$PWD/m2:$PATH" timeout 60 bash "$T/check-root-image.sh" a.img >/dev/null 2>&1; rc=$?
[ $rc != 0 ] && [ $rc != 124 ] && ck losetup-failure-fails PASS || ck losetup-failure-fails FAIL "rc=$rc"
t0=$(date +%s); PATH="$PWD/m3:$PATH" timeout 120 bash "$T/check-root-image.sh" a.img >/dev/null 2>&1; rc=$?; dt=$(( $(date +%s) - t0 ))
left=$(pgrep -f "$PWD/m3/redoxfs" | wc -l)
[ $rc != 0 ] && [ $rc != 124 ] && [ "$left" = 0 ] && ck stuck-fs-process-bounded PASS "${dt}s" || ck stuck-fs-process-bounded FAIL "rc=$rc ${dt}s left=$left"
pkill -9 -f "$PWD/m3/redoxfs" 2>/dev/null || true
# three-provider fuzz: GPT fields with fixed CRCs, sizes, JSON shapes.
gptset() { # IMG WHICH(primary|backup|both) OFFSET FORMAT VALUE
  python3 -I - "$@" <<'PY'
import struct, sys, zlib
img, which, off, fmt, val = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4], int(sys.argv[5])
f = open(img, "r+b"); f.seek(0, 2); last = f.tell() // 512 - 1
for lba in ([1] if which == "primary" else [last] if which == "backup" else [1, last]):
    f.seek(lba * 512); h = bytearray(f.read(512)); size = struct.unpack_from("<I", h, 12)[0]
    struct.pack_into(fmt, h, off, val)
    h[16:20] = b"\0\0\0\0"; struct.pack_into("<I", h, 16, zlib.crc32(bytes(h[:size])))
    f.seek(lba * 512); f.write(h)
PY
}
for v in 66 2048; do
  cp --sparse=always a.img h.img; gptset h.img both 40 "<Q" $v
  bash "$T/check-root-image.sh" h.img >/dev/null 2>&1 && ck "check-first-usable-$v" FAIL || ck "check-first-usable-$v" PASS
done
cp --sparse=always a.img h.img; gptset h.img both 48 "<Q" 10
python3 -I "$T/gptcheck.py" h.img >/dev/null 2>&1 && ck gpt-first-after-last FAIL || ck gpt-first-after-last PASS
for spec in "72 <Q 1152921504606846976" "80 <I 4294967295" "84 <I 4294967295" "80 <I 0" "84 <I 0" "80 <I 16777216"; do
  set -- $spec; cp --sparse=always a.img h.img; gptset h.img both $1 "$2" $3
  out=$(timeout 60 python3 -I "$T/gptcheck.py" h.img 2>&1); rc=$?
  { [ $rc = 1 ] && ! printf '%s' "$out" | grep -q Traceback; } && ck "gpt-field-$1-$3" PASS || ck "gpt-field-$1-$3" FAIL "rc=$rc"
done
printf '%0512d' 0 | tr 0 '\0' > tiny.img; printf 'EFI PART' >> tiny.img
out=$(python3 -I "$T/gptcheck.py" tiny.img 2>&1); rc=$?
{ [ $rc = 1 ] && ! printf '%s' "$out" | grep -q Traceback; } && ck gpt-tiny-file PASS || ck gpt-tiny-file FAIL "rc=$rc"
cp --sparse=always a.img h.img; truncate -s +200 h.img
python3 -I "$T/gptcheck.py" h.img >/dev/null 2>&1 && ck gpt-size-not-sector-multiple FAIL || ck gpt-size-not-sector-multiple PASS
J=$(sfdisk --json a.img)
lay() { printf '%s' "$J" | python3 -I -c "import json,sys; t=json.load(sys.stdin); pt=t['partitiontable']; $1; print(json.dumps(t))" | python3 -I "$T/layout.py" >/dev/null 2>&1; }
lay "pt['partitions'][0]['start']=True; pt['partitions'][0]['size']=True" && ck layout-bool FAIL || ck layout-bool PASS
lay "del pt['lastlba']" && ck layout-no-lastlba FAIL || ck layout-no-lastlba PASS
lay "pt['firstlba']=pt['partitions'][0]['start']+1" && ck layout-p1-before-firstlba FAIL || ck layout-p1-before-firstlba PASS
lay "pt['sectorsize']=4096" && ck layout-sectorsize FAIL || ck layout-sectorsize PASS
lay "del pt['sectorsize']" && ck layout-no-sectorsize FAIL || ck layout-no-sectorsize PASS
lay "pass" && ck layout-real-grown PASS || ck layout-real-grown FAIL
python3 -I "$T/gptcheck.py" a.img >/dev/null 2>&1 && ck gpt-real-grown PASS || ck gpt-real-grown FAIL
sleep 1; [ "$(loops)" = 0 ] && ck no-loops-left PASS || ck no-loops-left FAIL "$(loops)"
echo "SUMMARY $f fail"; [ $f = 0 ]
