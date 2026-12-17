# qubes-private(8)

## NAME
qubes-private - a Redox qube's persistent storage

## SYNOPSIS
Run once at boot by `05_qubes-private.service`.

## DESCRIPTION
Qubes gives every qube a root, a private and a volatile disk. Early at boot this formats the
private disk (the Xen PV disk scheme's entry 1, vbd 51728) as RedoxFS if it is blank (its
first 4 KiB all zero), leaves it alone if it holds something that isn't RedoxFS, and mounts
it as the scheme `rw` (`/scheme/rw`). Then, for each user directory in /home except root's,
it copies the home onto the private disk the first time (owner, group and mode kept) and makes
`/home/<name>` a symlink to `/scheme/rw/home/<name>`; the original moves to
`/home/.<name>.skel`. So a qube's home survives restarts while other changes go with the root
disk. Root's home (`/home/root`) stays on root, as /root does on Linux.

## FILES
`/scheme/logging/xen/qubes-private/qubes-private.log`

## SEE ALSO
xen-blkfrontd(8)
