# timeout(1)

## NAME
timeout - run a command with a time limit

## SYNOPSIS
`timeout [-s SIGNAL] [-k DURATION] DURATION COMMAND [ARG]...`

## DESCRIPTION
Runs COMMAND in its own process group. When DURATION has passed, sends SIGNAL (default
TERM) to the whole group, so whatever COMMAND started goes too; with `-k`, a KILL follows
once the second DURATION has passed. A subset of GNU timeout(1), written for the Redox
qubes, whose images have none. Every qrexec call made from inside a Redox qube
(`qvm-copy`, `qrexec-client-vm`) is meant to go through it, so a call waiting on a dom0
dialog can't hold the qube.

DURATION is a number, fractions allowed, with an optional suffix `s`, `m`, `h` or `d`.
SIGNAL is a name (`TERM`, `KILL`, `INT`, `HUP`, `QUIT`, `USR1`, `USR2`, with or without `SIG`)
or a number from 1 to 63.

## EXIT STATUS
124 when the limit was reached; 125 for a usage error; 126 when COMMAND can't be run; 127
when it isn't found; otherwise COMMAND's own status, or 128+N when signal N ended it.

## LIMITS
No `--preserve-status`, `--foreground` or `-v`. The command is always in its own group,
so it doesn't get the terminal's job-control signals.

## SEE ALSO
qrexec-client-vm(1), qvm-copy(1)
