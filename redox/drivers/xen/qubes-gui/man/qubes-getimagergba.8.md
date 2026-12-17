# qubes-getimagergba(8)

## NAME
qubes-getimagergba - the qrexec service qubes.GetImageRGBA: an icon for the Qubes app menu as raw RGBA

## SYNOPSIS
Installed as `/etc/qubes-rpc/qubes.GetImageRGBA`; run by qrexec-agent.

## DESCRIPTION
Reads one line: a file path, or `xdgicon:<name>` (looked up as `<name>.png` under
`/usr/share/icons`, the largest found). Answers `<width> <height>` on a line, then
width*height*4 bytes of RGBA, as the Linux service does.

## LIMITS
PNG only (Redox's icons are PNG); an icon larger than 512 pixels is scaled down. It reads
the file its caller names, as on Linux; dom0's policy limits the callers.

## SEE ALSO
qubes-getappmenus(8)
