# xen-control(8)

## NAME
xen-control - shut down or reboot a Redox qube when the toolstack asks

## SYNOPSIS
`xen-control`

## DESCRIPTION
Watches this domain's xenstore node `control/shutdown`. On "poweroff" or "reboot" (written by
libxl under qvm-shutdown) it clears the node, which libxl waits for, and stops the system as
Redox's own `shutdown` does (`/scheme/sys/kstop`). Advertises `control/feature-poweroff` and
`feature-reboot`, as Linux's drivers/xen/manage.c does. Sleeps on the watch; no polling.

Started at boot by `08_xen-control.service`.

## SEE ALSO
xenbusd
