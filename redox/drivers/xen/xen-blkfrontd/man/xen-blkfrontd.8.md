# xen-blkfrontd(8)

## NAME
xen-blkfrontd - the Xen PV disk frontend for Redox qubes

## SYNOPSIS
Started from the initfs by `29_xen-blkfrontd.service`; disks attached later (qvm-block)
are taken up by `31_xen-blkfront-hotplug.service`.

## DESCRIPTION
Speaks the blkif protocol to each disk's backend (dom0 for the qube's own disks, or the qube
that offers a disk attached with qvm-block, such as sys-usb) and serves the disks as a Redox
block scheme. Since hardening step 1 a request carries up to 11 segments (44 KiB) through 11
bounce pages granted once when the disk is set up; one request is in flight at a time.

What it refuses from a backend: a sector size outside the powers of two from
512 to 4096 or a size that overflows; more answers than requests (the disk returns EIO); a
request unanswered after 10 s (ETIMEDOUT, and its late answer is skipped by id, logged, so
later requests stay in step); a new request while 32 are unanswered.

## FILES
`/scheme/logging/xen/xen-blkfrontd/xen-blkfrontd.log`

## SEE ALSO
qubes-private(8), qubes-usb-import(8)
