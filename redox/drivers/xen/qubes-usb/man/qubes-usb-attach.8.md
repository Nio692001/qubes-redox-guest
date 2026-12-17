# qubes-usb-attach(8)

## NAME
qubes-usb-attach - the qrexec service qubes.USBAttach in a Redox qube

## SYNOPSIS
Installed as `/etc/qubes-rpc/qubes.USBAttach`; dom0 runs it as root with
`<backend qube> <device id>` on stdin.

## DESCRIPTION
Run when you attach a USB device to this qube (qvm-usb or the devices widget), as
qubes-usb-proxy's qubes.USBAttach on Linux. It calls `qubes.USB+<device id>` in the backend
(sys-usb) through qrexec-client-vm, with qubes-usb-import at this end of the link, and waits
until that reports the device ready (exit 0) or failed (exit 1, the reason on stderr). The
import keeps running for as long as the device stays attached.

## SEE ALSO
qubes-usb-import(8), qrexec-client-vm(1)
