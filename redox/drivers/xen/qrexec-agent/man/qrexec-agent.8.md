# qrexec-agent(8)

## NAME
qrexec-agent - run commands and Qubes RPC services in a Redox qube for dom0

## SYNOPSIS
`qrexec-agent` (started by `qubes-supervise` from `12_qrexec-agent.service`)

## DESCRIPTION
The Redox side of Qubes's qrexec, speaking the protocol of Qubes's qubes-core-qrexec. It
serves the control channel (vchan port 512) that dom0's qrexec-daemon for this qube connects
to. For each command dom0 sends, it connects to the data channel, runs the command and
relays its input, output and exit code.

A command line is `USER:COMMAND`. `QUBESRPC SERVICE[+ARG] SOURCE` runs a service file from
`/usr/local/etc/qubes-rpc` or `/etc/qubes-rpc` (first `SERVICE+ARG`, then `SERVICE`), with
`QREXEC_REMOTE_DOMAIN`, `QREXEC_SERVICE_FULL_NAME` and `QREXEC_SERVICE_ARGUMENT` set and ARG
as its first argument. A service name or argument containing `/` is refused, and only
regular files are run. Anything else runs as `sh -c COMMAND`. Either way it runs as the named
user, with uid, gid and home from `/etc/passwd`; root only when the user is root.

Calls from this qube arrive on the socket `/var/run/qubes/qrexec-agent` from
`qrexec-client-vm`; the agent passes them to dom0 and serves the data channel.

## LIMITS
A message from a calling qube over 64 KiB ends the call and kills the program (Linux's
largest data chunk). While the program isn't reading its input, the agent stops reading from
the caller, so the caller waits instead of the agent filling memory. A local request is capped at 65160 bytes.

A program the agent starts gets only its stdin, stdout and stderr: every other descriptor is
closed just before exec. Without that, about 1 call in 200 left the program
holding the agent's file table, its own stdin's write end included, so it never saw end of
input. As a cost, an exec failure after that point reports exit 1, not 127; a missing service
is refused before.

## FILES
`/scheme/logging/xen/qrexec-agent/qrexec-agent.log` (in memory, gone after a restart);
`/var/run/qubes/qrexec-agent`, the socket for local calls.

## SERVICES FOR DOM0
Three services in `/etc/qubes-rpc` answer calls dom0 makes on its own, as on Linux.
`qubes.WaitForRunningSystem` answers once boot has finished (the last init step writes
`/var/run/qubes-rc-done`), waiting up to 60 s. `qubes.SetDateTime` discards the time dom0
pushes and sets the clock from the clock qube with qubes-sync-time(8), the one time parser
the qube has. `qubes.PostInstall` runs `/etc/qubes/post-install.d/*.sh` and commits the
feature requests; see qvm-features-request(1).

## NOTES
Currently, a killed agent that `qubes-supervise` starts again is reached by dom0 again
without a qube restart. An agent that keeps failing is given up by `qubes-supervise`.

## SEE ALSO
qrexec-client-vm(1), qubes-supervise(8), qubesdb-agent(8), qvm-features-request(1)
