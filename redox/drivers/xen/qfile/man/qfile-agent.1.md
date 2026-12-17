# qfile-agent(1)

## NAME
qfile-agent - send files as the Qubes file copy stream

## SYNOPSIS
Run by qvm-copy(1) through `qrexec-client-vm @default qubes.Filecopy`.

## DESCRIPTION
Writes the named files and directories to stdout as Qubes's file copy stream, then reads the
receiver's result from stdin and reports it: the Redox version of Qubes's qfile-agent. The
receiving qube's qfile-unpacker decides where the files land (`~/QubesIncoming/<source>`).

## EXIT STATUS
0 when the receiver confirmed the copy; otherwise 1, with the receiver's error code and the
last file it saw on stderr ("file copy failed: ... (code N); last file: ...").

## SEE ALSO
qvm-copy(1), qfile-unpacker(8), timeout(1)
