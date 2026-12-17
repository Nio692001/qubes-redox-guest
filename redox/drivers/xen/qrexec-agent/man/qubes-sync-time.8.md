# qubes-sync-time(8)

## NAME
qubes-sync-time - set a Redox qube's clock from dom0

## SYNOPSIS
`qubes-sync-time [--once]`

## DESCRIPTION
Calls `qubes.GetDate+nanoseconds` in dom0 (through `qrexec-client-vm`) and sets the clock by
writing the new start time to `/scheme/sys/update_time_offset` (realtime = start +
monotonic). At boot it tries up to 10 times, 3 s apart (the agent may not answer yet), then
once every 6 hours. With `--once` it syncs one time and exits 0 on success, 1 on failure.

Started at boot by `15_qubes-sync-time.service`, after `12_qrexec-agent.service`.

## FILES
`/scheme/logging/xen/qubes-sync-time/qubes-sync-time.log`: each sync and how far it moved the
clock, or why it failed (before, these lines went to the boot console).

The timezone is not set here: qubesdb-agent copies `/usr/share/zoneinfo/<zone>` to
`/etc/localtime` from dom0's `/qubes-timezone` (timezone sync).

## SEE ALSO
qubes-supervise(8), qubesdb-agent

## REPLY RULES
At most 36 bytes of the reply are read; it must be ASCII and exactly 36
(`YYYY-MM-DDTHH:MM:SS,nnnnnnnnn+00:00` and a newline) or 26 (`YYYY-MM-DDTHH:MM:SS+00:00`
and a newline) bytes, UTC only, year 2024-2100; anything else is refused and the clock is
left as it was. A qube with the `clocksync` service on (the clock qube) does not sync.

## TEST OPTIONS (root)
`--check` reads a reply from stdin and prints `ACCEPTED <ns>` or `REFUSED <reason>` without
setting anything. `--skew SECS` moves the clock by SECS seconds (to show a correction).
