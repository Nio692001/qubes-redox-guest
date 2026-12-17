# xen-netfrontd(8)

## NAME
xen-netfrontd - Xen's paravirtual network card (netfront) for Redox

## SYNOPSIS
Started at boot by `06_xen-netfrontd.service`; serves `network.xen-vif-0`.

## DESCRIPTION
For device/vif/0 in xenstore (through the xenbus scheme) it shares a TX and an RX ring page
with the backend (the netvm) and makes one event channel, grants a fixed pool of TX and RX
buffer pages and posts the RX pages, publishes the ring refs, event channel and features,
goes to state 4 (Connected), waits for the backend to reach 4, then serves the card through
driver-network. Packets are copied in and out of the granted pages.

## LIMITS
rx-copy mode only: no checksum offload, no scatter-gather, no GSO; simple and slow on
purpose. The backend is checked as Linux's netfront checks it since XSA-391: more
than 256 responses stops the device, TX and RX ids are taken only for buffers the backend
holds, once, and packets over 64 KiB are dropped and counted. The driver doesn't notice its
backend going away (Linux sees the vif removed).

## SEE ALSO
xenbusd(8), qubesdb-agent(8)
