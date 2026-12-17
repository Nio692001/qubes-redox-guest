# qubes-usb-import(8)

## NAME
qubes-usb-import - use a USB device from sys-usb in a Redox qube

## SYNOPSIS
`qubes-usb-import STATEFILE BACKEND DEVICEID` (run by the `qubes.USBAttach` service)

## DESCRIPTION
Acts as a USB host controller for one device that BACKEND (normally sys-usb) exports. Its
standard input and output are the link to the backend's `qubes.USB` service: first a
`DEVICEID SPEED` line, then USB/IP. The device appears as the scheme
`usb.qubes-BACKEND-DEVICEID`, with the interface Redox's xhcid gives its class drivers, and
the matching class driver is started (usbscsid for storage, usbhidd for keyboards and mice).
STATEFILE gets `ok SCHEME` or `error REASON`.

dom0 checks BACKEND and DEVICEID before the service runs. Everything after that comes from
the backend and is checked: a reply's data length is capped at what was asked for, an
unrequested or out-of-order reply ends the link, and replies with isochronous descriptors end
it too. Text from the device is cleaned of control characters before it is logged.

## LIMITS
One transfer at a time; no isochronous transfers (no audio or video devices). A backend that
stops answering blocks the device's transfers (as Linux's vhci).

## FILES
`/scheme/logging/xen/qubes-usb-import/qubes-usb-import.log` (this program) and
`/scheme/logging/xen/qubes-usb-import/class-drivers.log` (output of the class drivers it starts,
usbscsid and usbhidd).

## SEE ALSO
qrexec-agent(8)
