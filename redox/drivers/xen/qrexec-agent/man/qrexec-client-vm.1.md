# qrexec-client-vm(1)

## NAME
qrexec-client-vm - call a Qubes RPC service from a Redox qube

## SYNOPSIS
`qrexec-client-vm TARGET SERVICE[+ARG] [PROGRAM [ARGS...]]`

## DESCRIPTION
Asks dom0 to run SERVICE (with ARG, if given) in qube TARGET. `@default` lets dom0's policy
pick the target, or ask the owner; a `$` in TARGET is read as `@`. dom0's policy decides
whether the call goes ahead.

Without PROGRAM, standard input goes to the service and the service's output comes out on
standard output and standard error. With PROGRAM, it is started with its standard output
going to the service and the service's output on its standard input, as on Linux.

The request goes to `qrexec-agent` over `/var/run/qubes/qrexec-agent`. The agent serves the
data channel and passes messages through, so this program needs no access to Xen and runs as
any user.

## EXIT STATUS
The service's exit code; 126 when dom0 refuses the call ("Request refused"); 1 when the
agent can't be reached; 2 for a usage error.

## LIMITS
A single message from the service side is capped at 1 MiB, as on Linux.

## SEE ALSO
qrexec-agent(8), qvm-copy(1)
