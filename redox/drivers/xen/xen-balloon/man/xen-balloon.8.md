# xen-balloon(8)

## NAME
xen-balloon - Qubes memory balancing in a Redox qube

## SYNOPSIS
`xen-balloon`

## DESCRIPTION
The two guest halves of Qubes's memory balancing. Balloon: watches xenstore `memory/target`
(KiB, written by dom0's qmemman) and passes it, in pages, to the kernel
(`/scheme/kernel.xen/balloon`), which gives free frames back to Xen or takes them again.
meminfo-writer: reports the memory in use, in KiB, to `memory/meminfo` so qmemman can size
the target; it checks every 0.1 s and writes only when the value moved by more than 30 MB,
as Linux's meminfo-writer does.

Started at boot by `09_xen-balloon.service`.

## SEE ALSO
xenbusd
