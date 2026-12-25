#!/usr/bin/python3 -I
"""gptcheck.py IMG: check both GPT headers of a disk image with 512-byte sectors.
The image must be a whole number of sectors and at least 6 sectors long. Each header
must have the "EFI PART" signature, a valid header CRC32, point at itself and at the
other header, have first usable <= last usable inside the disk, and carry the CRC32 of a
valid partition entry array of its own (the primary's after the primary header, the
backup's before the backup header), with 128-byte or larger entries (a multiple of 8) and
an array of at most 1 MiB. The backup header must be in the last sector, and both must
describe the same disk and entries. Exit 0 and print PASS, or print what is wrong and
exit 1; never a traceback."""
import struct, sys, zlib
SECTOR = 512
MAX_ARRAY = 1 << 20
def header(f, lba, total):
    f.seek(lba * SECTOR)
    h = f.read(SECTOR)
    if len(h) != SECTOR:
        return None, "short header sector"
    if h[:8] != b"EFI PART":
        return None, "no EFI PART signature"
    size = struct.unpack_from("<I", h, 12)[0]
    if not 92 <= size <= SECTOR:
        return None, f"header size {size}"
    crc = struct.unpack_from("<I", h, 16)[0]
    raw = bytearray(h[:size]); raw[16:20] = b"\0\0\0\0"
    if zlib.crc32(raw) != crc:
        return None, "header CRC32 mismatch"
    my, alt, first, last = struct.unpack_from("<QQQQ", h, 24)
    guid = bytes(h[56:72])
    entries_lba, n, esize, ecrc = struct.unpack_from("<QIII", h, 72)
    if esize < 128 or esize % 8:
        return None, f"entry size {esize}"
    if n < 1 or n * esize > MAX_ARRAY:
        return None, f"{n} entries of {esize} bytes"
    span = -(-n * esize // SECTOR)
    if not 2 <= entries_lba or entries_lba + span > total:
        return None, f"entry array at {entries_lba} outside the disk"
    if not 2 <= first <= last < total:
        return None, f"usable sectors {first}..{last} invalid for a {total}-sector disk"
    f.seek(entries_lba * SECTOR)
    entries = f.read(n * esize)
    if len(entries) != n * esize or zlib.crc32(entries) != ecrc:
        return None, "partition entry array CRC32 mismatch"
    return dict(my=my, alt=alt, first=first, last=last, guid=guid, entries_lba=entries_lba,
                n=n, esize=esize, span=span, entries=entries), None
def main(path):
    with open(path, "rb") as f:
        f.seek(0, 2); size = f.tell()
        if size % SECTOR or size < 6 * SECTOR:
            return f"image size {size} is not a whole number of sectors, at least 6"
        total = size // SECTOR
        p, why = header(f, 1, total)
        if not p:
            return f"primary header: {why}"
        b, why = header(f, total - 1, total)
        if not b:
            return f"backup header (last sector): {why}"
        if p["my"] != 1 or p["alt"] != total - 1:
            return f"primary header points at {p['my']}/{p['alt']}, want 1/{total - 1}"
        if b["my"] != total - 1 or b["alt"] != 1:
            return f"backup header points at {b['my']}/{b['alt']}, want {total - 1}/1"
        if (p["first"], p["last"], p["guid"], p["n"], p["esize"]) != (b["first"], b["last"], b["guid"], b["n"], b["esize"]) or p["entries"] != b["entries"]:
            return "primary and backup describe different disks or partitions"
        # Each entry array in its own place: the primary's right after the primary header and
        # before the first usable sector, the backup's right before the backup header and after
        # the last usable sector.
        span = p["span"]
        if p["entries_lba"] != 2 or p["entries_lba"] + span > p["first"]:
            return f"primary entry array at {p['entries_lba']}, want 2 and before {p['first']}"
        if b["entries_lba"] != total - 1 - span or b["entries_lba"] <= b["last"]:
            return f"backup entry array at {b['entries_lba']}, want {total - 1 - span} after {b['last']}"
    return None
if __name__ == "__main__":
    try:
        why = main(sys.argv[1])
    except (OSError, ValueError, OverflowError, MemoryError, struct.error) as e:
        why = f"cannot read the image: {type(e).__name__}: {e}"
    if why:
        print(f"FAIL gpt: {why}"); sys.exit(1)
    print("PASS gpt: both headers and entry arrays valid, backup in the last sector")
