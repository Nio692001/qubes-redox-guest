# qubes-gui-session(8)

## NAME
qubes-gui-session - start the Redox desktop in the qube's Qubes window, logged in as user

## SYNOPSIS
`qubes-gui-session` (at boot, from `31_qubes-gui-session.service`)
`qubes-gui-session --user` (run by Orbital)

## DESCRIPTION
At boot, with no arguments: if Orbital is installed, runs `orbital qubes-gui-session --user`
on its own virtual terminal; without Orbital it does nothing and the text console stays.
Orbital then runs `qubes-gui-session --user`, which becomes `user` (uid, gid, HOME, USER, as
qrexec-agent does for qvm-run) and runs the launcher (the taskbar). As a Linux qube's GUI
session, it starts without a login.

## SEE ALSO
qubes-gui(8)
