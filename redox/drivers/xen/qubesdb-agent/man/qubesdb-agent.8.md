# qubesdb-agent(8)

## NAME
qubesdb-agent - apply dom0's QubesDB settings in a Redox qube

## SYNOPSIS
`qubesdb-agent` (started by `qubes-supervise` from `11_qubesdb-agent.service`)

## DESCRIPTION
The QubesDB client: it connects to the qubesdb daemon dom0 runs for this qube (vchan port
111), reads every entry, then follows dom0's changes while the qube runs. From the entries it
sets:

1. the network, from `/qubes-ip`, `/qubes-gateway`, `/qubes-netmask` and
   `/qubes-primary-dns`: the address with a prefix wide enough that the gateway and DNS server
   are on-link, the default route, and the DNS server, both in netstack
   (`/scheme/netcfg/resolv/nameserver`) and in `/etc/net/dns`, the file programs' name lookups
   read;
2. the hostname, from `/name`, into `/etc/hostname`;
3. qvm-service switches, from `/qubes-service/NAME`, as files `/var/run/qubes-service/NAME`;
4. the keyboard layout, from `/keyboard-layout`, as one of Redox's six keymaps (any other
   layout stays US);
5. the timezone, from `/qubes-timezone`, by copying the matching file from
   `/usr/share/zoneinfo` to `/etc/localtime`; a name that isn't a plain zone path is ignored.

If qubesdb can't be reached within 30 s, it takes the address from the network backend's
entry in xenstore instead, with 10.139.1.1 (Qubes's usual first DNS address) as gateway and
DNS server; with no address there either, it leaves the network alone.

## LOCAL WRITES
The qube's own writes to dom0's qubesdb come only from qvm-features-request(1), through the
outbox `/var/run/qubes/qdb-out` (root only). The agent passes on a write only when its path
is `/features-request/<name>` (letters, digits, `.`, `_`, `-`; at most 63 bytes) and its
value is at most 3072 bytes; anything else is answered `refused` and logged. Each write
waits up to 10 s for dom0's acknowledgement.

## LIMITS
Messages over 1 MiB are refused. Service names containing `/` or starting with `.` are
ignored. Only the primary DNS server is used.

## FILES
`/scheme/logging/xen/qubesdb-agent/qubesdb-agent.log` (in memory); `/etc/net/dns`,
`/etc/hostname`, `/etc/localtime`, `/var/run/qubes-service/`, `/var/run/qubes/qdb-out/`.

## SEE ALSO
qrexec-agent(8), qubes-supervise(8), qubes-sync-time(8), qvm-features-request(1)
