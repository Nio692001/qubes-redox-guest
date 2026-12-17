# qvm-features-request(1)

## NAME
qvm-features-request - tell dom0 what this qube is and what it supports

## SYNOPSIS
`qvm-features-request KEY=VALUE... [--commit]`

## DESCRIPTION
As on a Linux qube. Each KEY=VALUE is written to dom0's qubesdb as `/features-request/KEY`;
`--commit` then calls dom0's `qubes.FeaturesRequest`, and dom0 reads the requests as
untrusted input and decides which features to set. The qube never sets a feature itself.

The writes go through qubesdb-agent(8): the command leaves each one in the agent's outbox,
`/var/run/qubes/qdb-out` (root only), and waits up to 15 s for the agent's answer. The agent
passes on nothing but feature requests: the path must be `/features-request/` plus a name of
letters, digits, `.`, `_` and `-`, at most 63 bytes in all, and the value at most 3072 bytes.

dom0 calls `qubes.PostInstall` in a template after an install or update. That service runs
every `/etc/qubes/post-install.d/*.sh` in name order and then `qvm-features-request --commit`.
The script shipped, `10-qubes-core-agent-features.sh`, requests `qrexec`, `vmexec`, `os`
(as `uname -s`), `os-distribution=redox`, `os-version`, `qubes-agent-version`, `gui` when
qubes-gui(8) is installed, `supported-service.updates-proxy-setup`, and one
`supported-rpc.<service>` for each file in `/etc/qubes-rpc`.

## EXIT STATUS
0 when every request was acknowledged by dom0's qubesdb and, with `--commit`, dom0 accepted
the call; 1 when a request was refused, got no answer, or the call to dom0 failed (for
example when dom0's policy refuses `qubes.FeaturesRequest` from this qube); 2 for a usage
error.

## FILES
`/var/run/qubes/qdb-out/<id>.req`, `<id>.res`: one request and its answer (`ok`, `refused`
or `timeout`). `/etc/qubes/post-install.d/`: the scripts `qubes.PostInstall` runs.

## LIMITS
dom0 keeps `os` only when it is a name it knows (Linux, Windows), so a Redox qube's `os`
stays unset. No end-of-life date and no `meminfo-writer` service are requested: Redox has
neither. Most features are kept only from a template or a standalone qube;
`supported-rpc.*` is kept from any qube. A `supported-*` set is replaced as a whole by each
request, so a script always sends the complete list.

## SEE ALSO
qubesdb-agent(8), qrexec-client-vm(1)
