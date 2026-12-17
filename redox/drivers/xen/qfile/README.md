# qfile (Xen/Qubes, this fork)

The Qubes file copy stream (qubes-linux-utils qrexec-lib, pack.c / unpack.c).

Sender to receiver, for each file: a header
  namelen u32 (including the NUL), mode u32, filelen u64,
  atime u32, atime_nsec u32, mtime u32, mtime_nsec u32   (32 bytes, little endian)
then the name (relative path, NUL-terminated), then `filelen` bytes: the
file's data, or a symlink's target; directories have none and are sent
before and again after their contents. A header with namelen 0 ends it.
Receiver to sender at the end: error_code u32, pad u32, crc32 u64, then
last_namelen u32 and that many bytes of the last name. The CRC-32 (IEEE,
zlib's) covers every byte the sender sent, end marker included.

## Files

- `qubes.Filecopy`
- `qvm-copy`
- source: `src/` (2 files)

## Logs

Daemons here log to `/scheme/logging/xen/<daemon>/<daemon>.log` (and `.ansi.log`), like other Redox drivers.

Generated 2026-11-26 from the module comment in `lib.rs`; edit that comment, not only this file.
