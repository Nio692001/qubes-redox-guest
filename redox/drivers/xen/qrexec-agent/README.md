# qrexec-agent (Xen/Qubes, this fork)

qrexec-agent: a minimal Qubes qrexec agent for a Redox qube .

Protocol as in Qubes's qubes-core-qrexec (libqrexec/qrexec.h, agent/):
- Control channel: the agent serves a vchan on port 512 at data/vchan/0/512
  in its own xenstore tree; dom0's qrexec-daemon for this qube connects as
  client. Each side sends MSG_HELLO {version u32}, the agent first.
- Messages are a header {type u32, len u32} (little endian) and `len` bytes.
- dom0 sends MSG_EXEC_CMDLINE / MSG_JUST_EXEC with {connect_domain u32,
  connect_port u32, cmdline NUL-terminated}. The agent connects as client to
  the data vchan dom0's side serves at
  /local/domain/<connect_domain>/data/vchan/<own domid>/<connect_port>,
  exchanges MSG_HELLO again, runs the command and relays MSG_DATA_STDIN (in),
  MSG_DATA_STDOUT / MSG_DATA_STDERR (out; length 0 = end of stream) and
  finally MSG_DATA_EXIT_CODE {u32}. When the data channel is done it sends
  MSG_CONNECTION_TERMINATED {connect_domain, connect_port} on the control
  channel so dom0 can reuse the port.
- cmdline is "user:command"; "nogui:" may follow the colon. "QUBESRPC
  <service>[+<arg>] <source domain>" runs an RPC service file from
  /usr/local/etc/qubes-rpc or /etc/qubes-rpc (first "<service>+<arg>", then
  "<service>"), with QREXEC_REMOTE_DOMAIN, QREXEC_SERVICE_FULL_NAME and
  QREXEC_SERVICE_ARGUMENT set and the argument as argv[1]. Anything else runs
  as `sh -c <command>`, as the named user (uid, gid and home from
  /etc/passwd; root only when the user is root).
- Calls from this qube : `qrexec-client-vm` connects to the unix
  socket /var/run/qubes/qrexec-agent and sends MSG_TRIGGER_SERVICE4 {source
  [64], target [64], request id [32], service NUL-terminated}, as Linux's
  does. The agent names the request "SOCKET<n>" and passes it to dom0 as
  MSG_TRIGGER_SERVICE3 {target [64], request id [32], service} (protocol 3).
  dom0's policy decides; then MSG_SERVICE_CONNECT {domain, port, "SOCKET<n>"}
  comes back and the agent writes {domain u32, port u32} to that client,
  which serves the data vchan itself; when the client closes the socket the
  agent sends MSG_CONNECTION_TERMINATED. MSG_SERVICE_REFUSED {request id
  [32]}: the agent closes the client's socket (it reports "Request refused").

## Files

- `12_qrexec-agent.service`
- `13_qubes-updates-proxy-forwarder.service`
- `15_qubes-sync-time.service`
- `man`
- `qubes-pkg`
- `qubes.VMShell`
- `qubes.WaitForSession`
- source: `src/` (2 files)

## Logs

Daemons here log to `/scheme/logging/xen/<daemon>/<daemon>.log` (and `.ansi.log`), like other Redox drivers.

Generated 2026-11-26 from the module comment in `main.rs`; edit that comment, not only this file.
