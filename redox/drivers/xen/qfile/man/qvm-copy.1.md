# qvm-copy(1)

## NAME
qvm-copy - copy files from a Redox qube to another qube

## SYNOPSIS
`qvm-copy [--to QUBE] FILE...`

## DESCRIPTION
Sends each FILE or directory (directories with everything in them) to another qube, which
receives them in `~/QubesIncoming/<this qube>/`. Without `--to`, dom0 asks which qube. It runs
`qrexec-client-vm TARGET qubes.Filecopy qfile-agent -- FILE...`.

Symbolic links are sent as links, not followed.

## EXIT STATUS
0 when the receiver reports success; otherwise not 0, with the receiver's reason and the
last file name it got on standard error. 126 when dom0 refuses the copy. 2 for a usage error.

## SEE ALSO
qrexec-client-vm(1), qfile-unpacker(8)
