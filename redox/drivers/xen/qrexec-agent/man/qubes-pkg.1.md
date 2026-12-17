# qubes-pkg(1)

## NAME
qubes-pkg - Redox's pkg through the Qubes update proxy

## SYNOPSIS
`qubes-pkg update NAME...` (any `pkg` arguments; see GUARD)

## DESCRIPTION
Runs Redox's `pkg` with HTTP_PROXY, HTTPS_PROXY and ALL_PROXY (and their lower-case forms)
set to `http://127.0.0.1:8082`, where qubes-updates-proxy-forwarder hands the connection to
the Qubes update proxy. For a template with no network, as dnf and apt are set up in Linux
templates.

## GUARD
The system parts of the image (packages `base`, `bootloader`, `initfs`, `installer`, `kernel`,
`pkgutils`, `redoxfs`, `relibc`) come from the fork's own build and change only with a new
tested image. pkg's repository is upstream Redox, whose versions of them have no Xen or Qubes
support. So qubes-pkg exits 64 with a message, without running pkg, for:
- `update` or `upgrade` with no package names (pkg would update every installed package);
- `install`, `update`, `upgrade` or `remove` naming a system package.
App packages by name, and every other command (`list`, `search`, `info`), pass through.
`QUBES_PKG_FORCE=1` skips the guard, for a deliberate test only.

## NOTES
dom0's Qubes Update tool doesn't drive Redox templates (it runs a Python agent the image
doesn't have); the Redox templates carry `skip-update` instead, so that tool leaves
them out.

## SEE ALSO
qubes-updates-proxy-forwarder(8)
