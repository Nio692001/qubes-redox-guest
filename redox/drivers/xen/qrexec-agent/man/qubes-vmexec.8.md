# qubes-vmexec(8)

## NAME
qubes-vmexec - the qubes.VMExec and qubes.VMExecGUI services

## SYNOPSIS
Run by qrexec-agent as `/etc/qubes-rpc/qubes.VMExec+<encoded command>` (`qvm-run --no-shell`).

## DESCRIPTION
Decodes the service argument as Qubes's qubesagent/vmexec.py encodes it (parts split by `+`,
a byte as `-HH` in capital hex, a literal `-` as `--`, otherwise only `[a-zA-Z0-9._]`) and runs
the command in place of this process, so stdin, stdout, stderr and the exit code are the
command's. An argument that doesn't decode is refused before anything runs.

## SEE ALSO
qrexec-agent(8)
