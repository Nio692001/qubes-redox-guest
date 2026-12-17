# qubes-usb (Xen/Qubes, this fork)

USB devices from sys-usb in a Redox qube, as qubes-usb-proxy does on Linux. Two programs:

## qubes-usb-attach

qubes.USBAttach for a Redox qube (as qubes-usb-proxy's qubes.USBAttach on Linux).

dom0 runs it as root with "<backend qube> <device id>" on stdin when you attach a USB
device to this qube. It calls qubes.USB+<device id> in the backend (sys-usb) through
qrexec-client-vm, with qubes-usb-import at this end of the link, and waits until that
reports the device ready (exit 0) or failed (exit 1, the reason on stderr). The import
keeps running for as long as the device stays attached.

## qubes-usb-import

qubes-usb-import: one USB device from sys-usb, as a USB host controller for Redox.

Run by qubes.USBAttach through qrexec-client-vm: stdin and stdout are the link to the
backend's qubes.USB service. The backend first sends "<devid> <speed>\n" (as Linux's
usb-export), then the link carries USB/IP (the usbip-host driver in sys-usb's kernel):
this end sends USBIP_CMD_SUBMIT, the backend answers USBIP_RET_SUBMIT. All header fields
are big-endian; control setup packets are as on the wire.

Redox side: the same driver interface xhcid offers its class drivers (xhcid_interface),
as scheme usb.qubes-<backend>-<device id>, port 1: descriptors, state, request,
configure, attach, detach, endpoints/<n>/ctl and data (n counts the configured
interface's endpoints from 1, as xhcid does). The class driver for the device (usbscsid
for USB storage, usbhidd for HID) is started as xhcid would start it.

One transfer at a time; no isochronous transfers. Usage: qubes-usb-import STATEFILE
BACKEND DEVICEID; the state file gets "ok <scheme>" or "error <reason>".

## Files

- source: `src/bin/qubes-usb-attach.rs`, `src/bin/qubes-usb-import.rs`
- installed as `/etc/qubes-rpc/qubes.USBAttach` and `/usr/bin/qubes-usb-import` (rx-assemble)

## Logs

Daemons here log to `/scheme/logging/xen/<daemon>/<daemon>.log` (and `.ansi.log`), like other Redox drivers.

Generated 2026-11-26 from the module comments in `src/bin/`; edit those comments, not only this file.
