# qfile-unpacker(8)

## NAME
qfile-unpacker - receive files copied from another qube

## SYNOPSIS
`qfile-unpacker [--allow-all-names]` (run by the `qubes.Filecopy` service)

## DESCRIPTION
Reads Qubes's file copy stream on standard input and writes the files into
`$HOME/QubesIncoming/$QREXEC_REMOTE_DOMAIN/`, then reports the result, a checksum of the
stream and the last name it handled on standard output, where the sender reads them.

The sending qube is not trusted. Names must be relative, with no empty, `.` or `..` parts,
and printable ASCII unless `--allow-all-names` is given; names and link targets are capped at
16 KiB. Every directory above a name must be a real directory, never a symbolic link, so no
chain of links can lead a write outside the copy. A link's target must stay inside
the copy. Existing files are never overwritten, and a directory entry that names an existing
non-directory is refused. Setuid, setgid and sticky bits are dropped.

## EXIT STATUS
0 on success; 1 otherwise, with the reason on standard error (for example "corrupted data or
a name the receiver refused", "a file with that name already exists in QubesIncoming").

## LIMITS
No size or file-count limit: a sender can fill the qube's private disk (each copy needs the
owner's choice in dom0's dialog, as on Linux).

## SEE ALSO
qvm-copy(1), qrexec-agent(8)
