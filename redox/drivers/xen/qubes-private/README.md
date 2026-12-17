# qubes-private (Xen/Qubes, this fork)

qubes-private: a Redox qube's persistent storage, as on Linux qubes.

Qubes gives every qube three disks: root (xvda: for a qube based on a
template, a copy of the template's root that Qubes throws away at every
shutdown), private (xvdb: the qube's own, kept) and volatile (xvdc). Linux
qubes format the private disk on first boot, mount it at /rw and keep /home
on it. This does the same for Redox, early at boot:

1. the private disk is the Xen PV disk scheme's entry 1 (vbd 51728);
2. if it's blank (first 4 KiB all zero), make a RedoxFS on it; if it holds
   something that isn't RedoxFS, leave it alone;
3. mount it as the scheme `rw` (/scheme/rw);
4. for each user directory in /home except root's: copy it onto the private
   disk the first time (owner, group and mode kept), then make /home/<name>
   a symlink to /scheme/rw/home/<name>; the original moves to
   /home/.<name>.skel. A qube based on a template finds the template's
   symlink already there; a new private disk then gets the home from
   /home/.<name>.skel.

So a qube's home survives restarts, while what it changes elsewhere goes
with the root disk. Root's home (/home/root) stays on root, as /root does
on Linux.

## Files

- `05_qubes-private.service`
- source: `src/` (1 files)

## Logs

Daemons here log to `/scheme/logging/xen/<daemon>/<daemon>.log` (and `.ansi.log`), like other Redox drivers.

Generated 2026-11-26 from the module comment in `main.rs`; edit that comment, not only this file.
