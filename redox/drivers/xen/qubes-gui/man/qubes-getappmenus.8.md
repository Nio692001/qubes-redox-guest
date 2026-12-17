# qubes-getappmenus(8)

## NAME
qubes-getappmenus - the qrexec service qubes.GetAppmenus: the qube's programs for the Qubes app menu

## SYNOPSIS
Installed as `/etc/qubes-rpc/qubes.GetAppmenus`; run by qrexec-agent.

## DESCRIPTION
Sends what a Linux qube's script sends: every `.desktop` file under
`$HOME/.local/share/applications`, `/usr/local/share/applications` and
`/usr/share/applications`, as `<file id>.desktop:<Key>=<Value>` lines from its
`[Desktop Entry]` section, with `Exec` replaced by `qubes-desktop-run <file id>.desktop`
(dom0 starts the program with qubes.StartApp), and a blank line after each file. Files with
`NoDisplay=true` or the Screensaver category are left out, as on Linux.

## SEE ALSO
qubes-startapp(8), qubes-getimagergba(8)
