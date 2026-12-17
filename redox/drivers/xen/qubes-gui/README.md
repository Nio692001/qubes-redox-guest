# qubes-gui (Xen/Qubes, this fork)

qubes-gui: the Redox desktop in a Qubes window (Qubes GUI).

A display driver, like vesad, whose screen is memory granted to dom0, and a Qubes GUI
agent on vchan port 6000 (protocol 1.7, as qubes-gui-agent-linux speaks it). Orbital and
the text console draw into the display as on any screen; this daemon copies each change
into the shared pages and tells dom0's qubes-guid which rectangle changed (MSG_SHMIMAGE).
dom0 maps the pages once (MSG_WINDOW_DUMP with their grant references) and shows them
as one window. Keys, buttons and pointer motion from dom0 go to inputd as Orbital events.

Threads: the main thread serves the display scheme; the agent thread owns the vchan and
reconnects whenever qubes-guid restarts. They share the screen pages and a damage
rectangle; the display thread wakes the agent through a pipe.

## Files

- `14_qubes-gui.service`
- `31_qubes-gui-session.service`
- `applications`
- `inputrc`
- source: `src/` (2 files)

## Logs

Daemons here log to `/scheme/logging/xen/<daemon>/<daemon>.log` (and `.ansi.log`), like other Redox drivers.

Generated 2026-11-26 from the module comment in `main.rs`; edit that comment, not only this file.
