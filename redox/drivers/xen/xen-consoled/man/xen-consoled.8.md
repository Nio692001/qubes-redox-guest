# xen-consoled(8)

## NAME
xen-consoled - the Xen PV console as a Redox driver

## SYNOPSIS
Started at boot by `07_xen-consoled.service`; getty runs on `/scheme/xencons/0`.

## DESCRIPTION
Maps the console ring page (HVM param console-pfn), binds its event channel through
kernel.xen (once bound, the kernel leaves console input alone) and serves the `xencons`
scheme: reading takes what dom0 typed (`xl console`, or the qube's console in Qubes), writing
puts text on the ring. getty on `/scheme/xencons/0` gives a login on the PV console without
an emulated serial port.

## SEE ALSO
xen-netfrontd(8)
