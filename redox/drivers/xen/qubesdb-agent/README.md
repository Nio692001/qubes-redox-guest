# qubesdb-agent (Xen/Qubes, this fork)

qubesdb-agent: the QubesDB client of a Redox qube.

dom0 runs a qubesdb daemon for every qube, serving a vchan on port 111; the
qube is the client. Messages are a 72-byte header (type u8, path [u8; 64]
NUL-padded, 3 bytes padding, data length u32 little-endian) and the data.
The client sends MULTIREAD and gets every entry as RESP_MULTIREAD, ending
with an empty path; later dom0 sends WRITE and RM, each answered with OK.
(Protocol as in Qubes's qubesdb and in mirage-qubes' independent client.)

From the database it sets up the network (/qubes-ip, /qubes-gateway,
/qubes-netmask, /qubes-primary-dns): the address with a prefix wide enough
that the gateway and DNS servers are on-link (Redox's routing table wants a
directly reachable gateway; the network qube answers ARP for them), then the
default route via the gateway and the DNS server. If qubesdb cannot be
reached within 30 s it falls back to the address Qubes writes into the vif
backend in xenstore (the stage 3 stopgap).

Stage 11, as Linux's qubes-early-vm-config does: the qube's name from /name
becomes the hostname (/etc/hostname), and qvm-service switches
(/qubes-service/<name> = 1 or 0) become files /var/run/qubes-service/<name>,
kept up to date while the qube runs.

Stage 14: the keyboard layout. dom0 writes its layout to /keyboard-layout as
"layout+variant+options" (e.g. "gb++", "us+dvorak+"; the qube's keyboard_layout
setting); it becomes inputd's keymap at boot and whenever dom0 changes it, as Linux's
GUI agent does with setxkbmap. Redox has six keymaps; any other layout stays US.

Redox Sprint 2: the timezone. dom0 writes the qube's zone name to
/qubes-timezone (e.g. "America/Los_Angeles"); the matching TZif file from
/usr/share/zoneinfo is copied to /etc/localtime, which relibc reads. A name that
isn't a plain zone path, or has no file, leaves /etc/localtime as it is.

## Files

- `11_qubesdb-agent.service`
- source: `src/` (1 files)

## Logs

Daemons here log to `/scheme/logging/xen/<daemon>/<daemon>.log` (and `.ansi.log`), like other Redox drivers.

Generated 2026-11-26 from the module comment in `main.rs`; edit that comment, not only this file.
