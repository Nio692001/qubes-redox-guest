# qubes-gui(8)

## NAME
qubes-gui - the Redox desktop in a Qubes window

## SYNOPSIS
Started at boot by `14_qubes-gui.service`.

## DESCRIPTION
A display driver, like vesad, whose screen is memory granted to dom0, and a Qubes GUI agent
on vchan port 6000 (protocol 1.7, as qubes-gui-agent-linux speaks it). Orbital and the text
console draw into the display as on any screen; qubes-gui copies each change into the shared
pages and tells dom0's qubes-guid which rectangle changed. dom0 maps the pages once and shows
them as one window. Keys, buttons and pointer motion from dom0 go to inputd as Orbital events.
The agent reconnects whenever qubes-guid restarts.

## LIMITS
Its peer is dom0 only: the vchan and the screen pages are offered to domain 0, so a sys-gui
can't be the GUI domain yet. A message over 1 MiB, from dom0 or from the local window
provider, ends that connection.

## FILES
`/var/run/qubes/qubes-gui`, the window provider's socket (mode 0600; Orbital in Qubes mode
runs as root).

## SEE ALSO
qubes-gui-session(8), qubes-startapp(8), qubes-getappmenus(8), qubes-getimagergba(8)
