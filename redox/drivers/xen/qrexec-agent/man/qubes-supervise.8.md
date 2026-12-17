# qubes-supervise(8)

## NAME
qubes-supervise - keep one Qubes agent running in a Redox qube

## SYNOPSIS
`qubes-supervise NAME PROGRAM [ARGS...]`

## DESCRIPTION
Redox's init starts a service once and only reaps it. `qubes-supervise` runs PROGRAM as
its child and starts it again when it exits, after a back-off of 1 s, doubling to at most
30 s. A run shorter than 60 s counts as a failed start, whatever its exit status; a run of
60 s or more resets the count and the back-off. After 5 failed starts in a row it gives up
and exits with status 1, leaving PROGRAM down until the qube restarts (fail closed), so a
crash loop is found and fixed rather than hidden. (The first version counted restarts inside
a 60 s window, which a slow loop never filled.)

It is the `cmd` of `11_qubesdb-agent.service` and `12_qrexec-agent.service`.

## FILES
`/scheme/logging/xen/qubes-supervise/NAME.log`: every start (with its pid), every exit with
its status and how long the program ran, every restart and the give-up. The logging scheme
is in memory: the log is gone after the qube restarts.

## LIMITS
Previously, a restarted `qrexec-agent` was not reached by dom0 again: dom0's
qrexec-daemon stayed on the old connection. The kernel now clears the vchan's live byte when
the dead agent's pages are freed, so dom0 sees the old agent gone; a restarted `qrexec-agent`
(restart-notify support) and `qubesdb-agent` (restart-notify support) are reached again without a qube restart (tracker
hardening).

## SEE ALSO
qrexec-agent, qubesdb-agent, qubes-sync-time(8)
