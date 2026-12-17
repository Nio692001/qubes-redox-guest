# qubes-startapp(8)

## NAME
qubes-startapp - the qrexec service qubes.StartApp: start a program from its .desktop file

## SYNOPSIS
Installed as `/etc/qubes-rpc/qubes.StartApp`; called as `qubes.StartApp+<file id>`.

## DESCRIPTION
Looks the id up as qubes.GetAppmenus names files (subdirectories joined with `-`), takes
`Exec` from `[Desktop Entry]`, drops the field codes (`%f`, `%u`, ...), and starts the
program in the background with no input or output, so the call returns at once and the
program keeps running in its own Qubes window. The argument is only compared with the listed
file ids, and `Exec` runs without a shell.

## SEE ALSO
qubes-getappmenus(8), qubes-gui(8)
