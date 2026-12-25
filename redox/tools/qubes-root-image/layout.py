#!/usr/bin/python3 -I
"""layout.py: read `sfdisk --json IMG` on stdin; exit 0 only for the Redox root layout:
GPT with 512-byte sectors and integer first and last usable sectors; exactly partitions
1, 2, 3 in that physical order, each with a positive integer start and size, all inside
the usable sectors and none overlapping the next; 1 = BIOS boot, 2 = EFI system, 3 =
Linux filesystem named REDOX and the last one on the disk. Prints why it refuses."""
import json, sys
BIOS_BOOT = "21686148-6449-6E6F-744E-656564454649"
EFI_SYSTEM = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"
LINUX_FS = "0FC63DAF-8483-4772-8E79-3D69D8477DE4"
WANT_TYPES = [BIOS_BOOT, EFI_SYSTEM, LINUX_FS]
def is_int(x):
    # JSON true/false are Python bools, which are ints: refuse them.
    return type(x) is int

def check(t):
    pt = t["partitiontable"]
    if pt.get("label") != "gpt":
        return "not a GPT disk"
    if not is_int(pt.get("sectorsize")) or pt.get("sectorsize") != 512:
        return f"sector size {pt.get('sectorsize')!r}, want 512"
    first, last = pt.get("firstlba"), pt.get("lastlba")
    if not (is_int(first) and is_int(last)) or not 0 < first <= last:
        return f"usable sectors {first!r}..{last!r} missing or invalid"
    parts = pt.get("partitions", [])
    if len(parts) != 3:
        return f"{len(parts)} partitions, want 3"
    nums = [int(p["node"][len(p["node"].rstrip("0123456789")):] or 0) for p in parts]
    if nums != [1, 2, 3]:
        return f"partition numbers {nums}, want [1, 2, 3]"
    for i, p in enumerate(parts):
        if not (is_int(p.get("start")) and is_int(p.get("size"))) or p["size"] <= 0 or p["start"] <= 0:
            return f"partition {i + 1} has no positive start and size"
        if p.get("type", "").upper() != WANT_TYPES[i]:
            return f"partition {i + 1} is type {p.get('type')}, want {WANT_TYPES[i]}"
    for a, b in zip(parts, parts[1:]):
        if a["start"] + a["size"] > b["start"]:
            return "partitions overlap or are out of order"
    if parts[2].get("name") != "REDOX":
        return f"partition 3 is named {parts[2].get('name')!r}, want 'REDOX'"
    if parts[0]["start"] < first:
        return "partition 1 starts before the first usable sector"
    if parts[2]["start"] + parts[2]["size"] - 1 > last:
        return "partition 3 runs past the last usable sector"
    return None
try:
    why = check(json.load(sys.stdin))
except (ValueError, KeyError, TypeError, AttributeError, RecursionError) as e:
    why = f"cannot read the partition table: {e}"
if why:
    print(f"FAIL layout: {why}", file=sys.stderr)
    sys.exit(1)
print("PASS layout")
