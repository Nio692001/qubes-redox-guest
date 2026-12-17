# xenbusd(8)

## NAME
xenbusd - the one xenstore connection of this Xen guest, shared through the xenbus scheme

## SYNOPSIS
Started from the initfs at boot by `30_xenbusd.service`.

## DESCRIPTION
Connects through the xenstore ring (mapped with the memory scheme) and its event channel
(from `/scheme/kernel.xen`), checks the connection by reading this domain's name, then
serves the `xenbus` scheme to the other drivers. One event queue waits on both the scheme
socket and the xenstore event channel, so watch events reach their handles, and their
readers' event queues, without polling.

## LIMITS
The scheme is root-only. A xenstore message over 4096 bytes (XENSTORE_PAYLOAD_MAX) is
refused, as Linux's xenbus does.

## SEE ALSO
xen-netfrontd(8), xen-blkfrontd(8), qubesdb-agent(8)
