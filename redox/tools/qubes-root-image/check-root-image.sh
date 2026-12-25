#!/bin/bash
# check-root-image.sh IMG [SIZE_MIB]
# Checks a Redox Qubes root image (a regular file, not a symlink): the disk is SIZE_MIB
# (decimal, default 5120) MiB; the layout is the Redox one (layout.py); both GPT headers and
# their own entry arrays are valid with the backup at the end (gptcheck.py; sfdisk --verify
# alone misses a corrupt backup); partition 3 (RedoxFS) runs to the last usable sector; and
# RedoxFS fills at least 95% of partition 3 with the kernel present. Any check that cannot
# run is a FAIL. Cleans up its mount, filesystem process and loop device on every exit,
# with bounded waits; a cleanup failure is a FAIL.
# Needs root (losetup), sfdisk, python3 and the host redoxfs tool.
set -u
IMG=${1:?image}; SIZE=${2:-5120}
here=$(cd "$(dirname "$0")" && pwd)
f=0; L=""; M=""; FSPID=""; CLEANED=0
ck() { echo "$2 $1 ${3:-}"; [ "$2" = PASS ] || f=$((f+1)); }
cleanup() {
  [ "$CLEANED" = 1 ] && return 0
  CLEANED=1
  local bad=0
  if [ -n "$M" ] && mountpoint -q "$M"; then umount "$M" || bad=1; fi
  if [ -n "$FSPID" ]; then
    # Give it 5 s to exit after the unmount, then SIGTERM, then SIGKILL, 5 s each; wait
    # only for a process that is gone, so a stuck one never blocks the loop cleanup.
    gone() { ! kill -0 "$FSPID" 2>/dev/null; }
    for sig in "" TERM KILL; do
      [ -n "$sig" ] && { kill -s "$sig" "$FSPID" 2>/dev/null || true; bad=1; }
      for i in $(seq 20); do gone && break; sleep 0.25; done
      gone && break
    done
    if gone; then wait "$FSPID" 2>/dev/null || true; else bad=1; fi
  fi
  if [ -n "$L" ]; then
    losetup -d "$L" 2>/dev/null || bad=1
    for i in $(seq 20); do losetup "$L" >/dev/null 2>&1 || break; sleep 0.25; done
    losetup "$L" >/dev/null 2>&1 && bad=1
  fi
  if [ -n "$M" ]; then rmdir "$M" 2>/dev/null || bad=1; fi
  return $bad
}
trap 'cleanup' EXIT
trap 'exit 130' INT TERM
fail_exit() { ck "$1" FAIL "${2:-}"; echo "SUMMARY $f fail"; exit 1; }
[[ $SIZE =~ ^[0-9]{1,7}$ ]] || fail_exit size-arg "must be whole MiB"
WANT=$((10#$SIZE))
[ -f "$IMG" ] && [ ! -L "$IMG" ] || fail_exit regular-file "$IMG is not a regular file (symlinks refused)"
size=$(stat -c %s -- "$IMG") || fail_exit stat
[ "$size" = $(( WANT * 1048576 )) ] && ck disk-size PASS "${size}B" || ck disk-size FAIL "${size}B want $(( WANT * 1048576 ))B"
v=$(sfdisk --json "$IMG" | python3 -I "$here/layout.py" 2>&1) && ck layout PASS || ck layout FAIL "$v"
v=$(sfdisk --verify "$IMG" 2>&1) && ck gpt-verify PASS || ck gpt-verify FAIL "$(printf '%s' "$v" | tr '\n' ' ')"
v=$(python3 -I "$here/gptcheck.py" "$IMG" 2>&1) && ck gpt-headers PASS || ck gpt-headers FAIL "$v"
dump=$(sfdisk -d "$IMG" 2>/dev/null)
last=$(printf '%s\n' "$dump" | awk '/^last-lba:/{print $2}')
total=$(( size / 512 ))
# GPT: backup header in the last sector, 32 sectors of entries before it.
[ "$last" = $(( total - 34 )) ] && ck gpt-backup-at-end PASS "last-lba=$last" || ck gpt-backup-at-end FAIL "last-lba=$last disk=$total"
p3=$(printf '%s\n' "$dump" | grep -E '3 : start=' | head -1)
p3s=$(printf '%s' "$p3" | sed -n -E 's/.*start= *([0-9]+).*/\1/p'); p3n=$(printf '%s' "$p3" | sed -n -E 's/.*size= *([0-9]+).*/\1/p')
[[ $p3s =~ ^[0-9]+$ && $p3n =~ ^[0-9]+$ ]] || fail_exit p3-read "p3='$p3'"
[ $(( p3s + p3n - 1 )) = "$last" ] && ck p3-to-end PASS "end=$(( p3s + p3n - 1 ))" || ck p3-to-end FAIL "p3='$p3'"
M=$(mktemp -d) || fail_exit mktemp
L=$(losetup -fP --show "$IMG") || { L=""; fail_exit losetup; }
redoxfs "${L}p3" "$M" >/dev/null 2>&1 & FSPID=$!
for i in $(seq 40); do mountpoint -q "$M" && break; sleep 0.25; done
if mountpoint -q "$M"; then
  st=$(stat -f -c '%b %S' -- "$M" 2>/dev/null) || st=""
  if [[ $st =~ ^([0-9]+)\ ([0-9]+)$ ]]; then
    fs=$(( BASH_REMATCH[1] * BASH_REMATCH[2] / 1048576 )); part=$(( p3n / 2048 ))
    [ $(( fs * 100 )) -ge $(( part * 95 )) ] && ck redoxfs-fills-p3 PASS "fs=${fs}MiB p3=${part}MiB" || ck redoxfs-fills-p3 FAIL "fs=${fs}MiB p3=${part}MiB"
  else
    ck redoxfs-size FAIL "statfs failed: '${st}'"
  fi
  test -s "$M/usr/lib/boot/kernel" && ck kernel-present PASS || ck kernel-present FAIL
else
  ck redoxfs-mount FAIL
fi
cleanup && ck cleanup PASS || ck cleanup FAIL "umount, filesystem process, losetup -d or rmdir failed"
echo "SUMMARY $f fail"; [ $f = 0 ]
