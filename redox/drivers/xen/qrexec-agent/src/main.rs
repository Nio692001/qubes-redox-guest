//! qrexec-agent: a minimal Qubes qrexec agent for a Redox qube .
//!
//! Protocol as in Qubes's qubes-core-qrexec (libqrexec/qrexec.h, agent/):
//! - Control channel: the agent serves a vchan on port 512 at data/vchan/0/512
//!   in its own xenstore tree; dom0's qrexec-daemon for this qube connects as
//!   client. Each side sends MSG_HELLO {version u32}, the agent first.
//! - Messages are a header {type u32, len u32} (little endian) and `len` bytes.
//! - dom0 sends MSG_EXEC_CMDLINE / MSG_JUST_EXEC with {connect_domain u32,
//!   connect_port u32, cmdline NUL-terminated}. The agent connects as client to
//!   the data vchan dom0's side serves at
//!   /local/domain/<connect_domain>/data/vchan/<own domid>/<connect_port>,
//!   exchanges MSG_HELLO again, runs the command and relays MSG_DATA_STDIN (in),
//!   MSG_DATA_STDOUT / MSG_DATA_STDERR (out; length 0 = end of stream) and
//!   finally MSG_DATA_EXIT_CODE {u32}. When the data channel is done it sends
//!   MSG_CONNECTION_TERMINATED {connect_domain, connect_port} on the control
//!   channel so dom0 can reuse the port.
//! - cmdline is "user:command"; "nogui:" may follow the colon. "QUBESRPC
//!   <service>[+<arg>] <source domain>" runs an RPC service file from
//!   /usr/local/etc/qubes-rpc or /etc/qubes-rpc (first "<service>+<arg>", then
//!   "<service>"), with QREXEC_REMOTE_DOMAIN, QREXEC_SERVICE_FULL_NAME and
//!   QREXEC_SERVICE_ARGUMENT set and the argument as argv[1]. Anything else runs
//!   as `sh -c <command>`, as the named user (uid, gid and home from
//!   /etc/passwd; root only when the user is root).
//! - Calls from this qube : `qrexec-client-vm` connects to the unix
//!   socket /var/run/qubes/qrexec-agent and sends MSG_TRIGGER_SERVICE4 {source
//!   [64], target [64], request id [32], service NUL-terminated}, as Linux's
//!   does. The agent names the request "SOCKET<n>" and passes it to dom0 as
//!   MSG_TRIGGER_SERVICE3 {target [64], request id [32], service} (protocol 3).
//!   dom0's policy decides; then MSG_SERVICE_CONNECT {domain, port, "SOCKET<n>"}
//!   comes back and the agent writes {domain u32, port u32} to that client,
//!   which serves the data vchan itself; when the client closes the socket the
//!   agent sends MSG_CONNECTION_TERMINATED. MSG_SERVICE_REFUSED {request id
//!   [32]}: the agent closes the client's socket (it reports "Request refused").
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use xen_vchan::{waker, xs_read, Vchan, Waker};

mod forksrv;

const MSG_EXEC_CMDLINE: u32 = 0x200;
const MSG_JUST_EXEC: u32 = 0x201;
const MSG_SERVICE_CONNECT: u32 = 0x202;
const MSG_SERVICE_REFUSED: u32 = 0x203;
const MSG_CONNECTION_TERMINATED: u32 = 0x211;
const MSG_TRIGGER_SERVICE3: u32 = 0x212;
const MSG_TRIGGER_SERVICE4: u32 = 0x213;
const TRIGGER_PATH: &str = "/var/run/qubes/qrexec-agent";
const MSG_HELLO: u32 = 0x300;
const MSG_DATA_STDIN: u32 = 0x190;
const MSG_DATA_STDOUT: u32 = 0x191;
const MSG_DATA_STDERR: u32 = 0x192;
const MSG_DATA_EXIT_CODE: u32 = 0x193;

/// Protocol 3 (Qubes 4.1-4.2): 64 KiB chunks. Version 4 only adds a VM-initiated
/// message this agent doesn't send; dom0 uses the lower of the two versions.
const PROTOCOL_VERSION: u32 = 3;
const CTRL_PORT: u32 = 512;
const CHUNK: usize = 4096;
/// Largest data message a peer may send (Linux: MAX_DATA_CHUNK_V3).
const MAX_DATA_CHUNK: usize = 65536;
const EXIT_NOT_FOUND: u32 = 127;
const EXIT_PROBLEM: u32 = 125;
const SERVICE_DIRS: [&str; 2] = ["/usr/local/etc/qubes-rpc", "/etc/qubes-rpc"];

fn hdr(ty: u32, len: u32) -> [u8; 8] {
    let mut h = [0u8; 8];
    h[..4].copy_from_slice(&ty.to_le_bytes());
    h[4..].copy_from_slice(&len.to_le_bytes());
    h
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

/// Take one whole message off the front of `buf`; `Ok(None)` until it has all
/// arrived. A length over `max` is refused: otherwise a caller makes the agent
/// hold up to 4 GiB for one message.
fn take_msg(buf: &mut Vec<u8>, max: usize) -> Result<Option<(u32, Vec<u8>)>, String> {
    if buf.len() < 8 {
        return Ok(None);
    }
    let (untrusted_type, untrusted_len) = (u32_at(buf, 0), u32_at(buf, 4) as usize);
    if untrusted_len > max {
        return Err(format!(
            "message {untrusted_type:#x} of {untrusted_len} bytes (at most {max})"
        ));
    }
    if buf.len() < 8 + untrusted_len {
        return Ok(None);
    }
    let data = buf[8..8 + untrusted_len].to_vec();
    buf.drain(..8 + untrusted_len);
    Ok(Some((untrusted_type, data)))
}

/// Read exactly `buf.len()` bytes, nudging the peer once a second while
/// nothing arrives (an event can merge with an earlier one). `None` = forever.
fn recv_exact(v: &mut Vchan, buf: &mut [u8], timeout: Option<Duration>) -> Result<(), String> {
    let start = Instant::now();
    let mut last = Instant::now();
    let mut got = 0;
    while got < buf.len() {
        let n = v.read(&mut buf[got..]);
        got += n;
        if n == 0 {
            if v.peer_state() == 0 {
                return Err("peer closed the channel".into());
            }
            if timeout.is_some_and(|t| start.elapsed() > t) {
                return Err("timed out".into());
            }
            if last.elapsed() > Duration::from_secs(1) {
                v.notify_peer();
                last = Instant::now();
            }
            v.wait(Duration::from_millis(500));
        } else {
            last = Instant::now();
        }
    }
    Ok(())
}

/// hardening test : creating a thread and forking a service child never overlap.
/// The stall seen on 18g/18h froze the main loop inside a thread spawn while another
/// thread was forking a service (agent log and ps at the stall, 2026-12-03).
static SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// hardening diag : who holds SPAWN_LOCK and since when; the relay watchdog logs a
/// holder kept for more than 10 s.
static SPAWN_HOLDER: Mutex<Option<(&'static str, Instant)>> = Mutex::new(None);

struct SpawnGuard(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl Drop for SpawnGuard {
    fn drop(&mut self) {
        *SPAWN_HOLDER.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

fn sl(tag: &'static str) -> SpawnGuard {
    let g = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    *SPAWN_HOLDER.lock().unwrap_or_else(|e| e.into_inner()) = Some((tag, Instant::now()));
    SpawnGuard(g)
}

fn spawn_thread<F: FnOnce() + Send + 'static>(f: F) {
    let _g = sl("thread_spawn");
    thread::spawn(f);
}


fn send(v: &mut Vchan, ty: u32, data: &[u8]) -> Result<(), String> {
    let mut m = hdr(ty, data.len() as u32).to_vec();
    m.extend_from_slice(data);
    v.send(&m, Duration::from_secs(60))
        .map_err(|e| e.to_string())
}

fn handshake(v: &mut Vchan, what: &str) -> Result<u32, String> {
    send(v, MSG_HELLO, &PROTOCOL_VERSION.to_le_bytes())?;
    let mut h = [0u8; 12];
    recv_exact(v, &mut h, Some(Duration::from_secs(60)))
        .map_err(|e| format!("{what} hello: {e}"))?;
    if u32_at(&h, 0) != MSG_HELLO || u32_at(&h, 4) != 4 {
        return Err(format!(
            "{what}: bad hello (type {:#x}, len {})",
            u32_at(&h, 0),
            u32_at(&h, 4)
        ));
    }
    Ok(u32_at(&h, 8).min(PROTOCOL_VERSION))
}

/// What to run for a cmdline from dom0.
struct Job {
    user: String,
    program: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    label: String,
}

fn parse(untrusted_cmdline: &str) -> Result<Job, (u32, String)> {
    let (user, rest) = untrusted_cmdline
        .split_once(':')
        .ok_or((EXIT_PROBLEM, format!("no user in {untrusted_cmdline:?}")))?;
    let rest = rest.strip_prefix("nogui:").unwrap_or(rest);
    let Some(rpc) = rest.strip_prefix("QUBESRPC ") else {
        return Ok(Job {
            user: user.into(),
            program: "/usr/bin/sh".into(),
            args: vec!["-c".into(), rest.into()],
            env: vec![],
            label: rest.into(),
        });
    };
    let mut parts = rpc.split(' ');
    let untrusted_descriptor = parts
        .next()
        .filter(|d| !d.is_empty())
        .ok_or((EXIT_PROBLEM, "empty service".to_string()))?;
    let source = parts.next().unwrap_or("dom0").to_string();
    let (name, arg) = match untrusted_descriptor.split_once('+') {
        Some((n, a)) => (n, a),
        None => (untrusted_descriptor, ""),
    };
    if name.is_empty() || name.contains('/') || arg.contains('/') {
        return Err((
            EXIT_PROBLEM,
            format!("bad service name {untrusted_descriptor:?}"),
        ));
    }
    let full = format!("{name}+{arg}");
    let mut candidates = Vec::new();
    for d in SERVICE_DIRS {
        if !arg.is_empty() {
            candidates.push(format!("{d}/{full}"));
        }
        candidates.push(format!("{d}/{name}"));
    }
    let program = candidates
        .into_iter()
        .find(|p| std::path::Path::new(p).is_file())
        .ok_or((EXIT_NOT_FOUND, format!("service {full} not found")))?;
    let mut env = vec![
        ("QREXEC_REMOTE_DOMAIN".to_string(), source),
        ("QREXEC_SERVICE_FULL_NAME".to_string(), full.clone()),
        ("QREXEC_REQUESTED_TARGET_TYPE".to_string(), String::new()),
    ];
    let mut args = Vec::new();
    if untrusted_descriptor.contains('+') {
        env.push(("QREXEC_SERVICE_ARGUMENT".to_string(), arg.to_string()));
        if !arg.is_empty() {
            args.push(arg.to_string());
        }
    }
    Ok(Job {
        user: user.into(),
        program,
        args,
        env,
        label: format!("QUBESRPC {full}"),
    })
}

/// A user from /etc/passwd (Redox: name;uid;gid;gecos;home;shell): (uid, gid, home).
fn account(name: &str) -> Option<(u32, u32, String)> {
    let pw = std::fs::read_to_string("/etc/passwd").ok()?;
    pw.lines().find_map(|l| {
        let f: Vec<&str> = if l.contains(';') {
            l.split(';').collect()
        } else {
            l.split(':').collect()
        };
        // Redox: name;uid;gid;gecos;home;shell  -  Linux: name:x:uid:gid:gecos:home:shell
        let (u, g, h) = if l.contains(';') {
            (1, 2, 4)
        } else {
            (2, 3, 5)
        };
        (f.len() > h && f[0] == name)
            .then(|| Some((f[u].parse().ok()?, f[g].parse().ok()?, f[h].to_string())))?
    })
}

/// Three descriptors on the null device, for a service started without output (MSG_JUST_EXEC).
fn null3() -> Result<[std::os::unix::io::RawFd; 3], String> {
    use std::os::unix::io::IntoRawFd;
    let open = || {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/scheme/null")
            .map(|f| f.into_raw_fd())
            .map_err(|e| format!("null device: {e}"))
    };
    Ok([open()?, open()?, open()?])
}

/// The service's pipes: ours (stdin writer, stdout reader, stderr reader) and theirs
/// (stdin reader, stdout writer, stderr writer, handed to the fork server).
fn pipes() -> Result<((std::fs::File, std::fs::File, std::fs::File), [std::os::unix::io::RawFd; 3]), String> {
    use std::os::unix::io::FromRawFd;
    let mut a = [0 as libc::c_int; 2];
    let mut b = [0 as libc::c_int; 2];
    let mut c = [0 as libc::c_int; 2];
    unsafe {
        if libc::pipe(a.as_mut_ptr()) != 0 {
            return Err(format!("pipe: {}", std::io::Error::last_os_error()));
        }
        if libc::pipe(b.as_mut_ptr()) != 0 {
            let e = std::io::Error::last_os_error();
            libc::close(a[0]);
            libc::close(a[1]);
            return Err(format!("pipe: {e}"));
        }
        if libc::pipe(c.as_mut_ptr()) != 0 {
            let e = std::io::Error::last_os_error();
            for fd in [a[0], a[1], b[0], b[1]] {
                libc::close(fd);
            }
            return Err(format!("pipe: {e}"));
        }
        Ok((
            (
                std::fs::File::from_raw_fd(a[1]),
                std::fs::File::from_raw_fd(b[0]),
                std::fs::File::from_raw_fd(c[0]),
            ),
            [a[0], b[1], c[1]],
        ))
    }
}

/// Pass stdout or stderr of the child to the main data loop, chunk by chunk;
/// an empty chunk marks the end.
fn pump(mut r: impl Read + Send + 'static, ty: u32, tx: mpsc::Sender<(u32, Vec<u8>)>, wk: Waker) {
    spawn_thread(move || {
        let mut buf = vec![0u8; CHUNK];
        loop {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => {
                    let _ = tx.send((ty, Vec::new()));
                    wk.wake();
                    return;
                }
                Ok(n) => {
                    if tx.send((ty, buf[..n].to_vec())).is_err() {
                        return;
                    }
                    wk.wake();
                }
            }
        }
    });
}

/// open data channels per remote domain (dom0 not counted).
const PER_DOMAIN_CALLS: u32 = 8;
static OPEN_CALLS: std::sync::Mutex<Option<std::collections::HashMap<u32, u32>>> = std::sync::Mutex::new(None);

struct DomainSlot(u32);

impl DomainSlot {
    fn take(domain: u32) -> Option<DomainSlot> {
        if domain == 0 {
            return Some(DomainSlot(0));
        }
        let mut g = OPEN_CALLS.lock().unwrap_or_else(|e| e.into_inner());
        let m = g.get_or_insert_with(std::collections::HashMap::new);
        let n = m.entry(domain).or_insert(0);
        if *n >= PER_DOMAIN_CALLS {
            return None;
        }
        *n += 1;
        Some(DomainSlot(domain))
    }
}

impl Drop for DomainSlot {
    fn drop(&mut self) {
        if self.0 == 0 {
            return;
        }
        let mut g = OPEN_CALLS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = g.as_mut() {
            if let Some(n) = m.get_mut(&self.0) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    m.remove(&self.0);
                }
            }
        }
    }
}

/// One request from dom0: connect the data channel, run, relay, report.
fn data_connection(
    own: u32,
    ty: u32,
    domain: u32,
    port: u32,
    cmdline: String,
) -> Result<(), String> {
    // at most PER_DOMAIN_CALLS data channels open at once to any one qube other
    // than dom0. Each maps up to 33 of the guest's 1024 grant-map slots; without a cap a caller
    // that keeps calls open (a service waiting on stdin) could fill them and cut dom0's own calls.
    let _slot = match DomainSlot::take(domain) {
        Some(s) => s,
        None => return Err(format!("domain {domain} already has {PER_DOMAIN_CALLS} open calls; refused")),
    };
    let path = format!("/local/domain/{domain}/data/vchan/{own}/{port}");
    let start = Instant::now();
    let mut back = Duration::from_millis(10);
    let mut v = loop {
        if xs_read(&format!("{path}/event-channel")).is_ok() {
            let made = {
                let _g = sl("vchan_client");
                Vchan::client(domain as u16, &path)
            };
            match made {
                Ok(v) => break v,
                Err(e) => return Err(format!("data channel {path}: {e}")),
            }
        }
        if start.elapsed() > Duration::from_secs(120) {
            return Err(format!("data channel {path} never appeared"));
        }
        // Sleep between looks. This was a yield loop, which kept a vCPU at 100 % for up
        // to 120 s for every call whose data vchan never came (its caller had given up): a few
        // of those starve a 2-vCPU qube. 10 ms backing off to 50 ms; xen-blkfrontd's 20 ms
        // sleeps show sleeps of this size wake on Redox.
        thread::sleep(back);
        back = (back * 2).min(Duration::from_millis(50));
    };
    handshake(&mut v, "data")?;

    let job = parse(&cmdline);
    let job = match job {
        Ok(j) => j,
        Err((code, why)) => {
            log::warn!("qrexec-agent: {why}");
            send(&mut v, MSG_DATA_STDOUT, &[])?;
            send(&mut v, MSG_DATA_STDERR, &[])?;
            return send(&mut v, MSG_DATA_EXIT_CODE, &code.to_le_bytes());
        }
    };
    // the service is forked by the fork server (forksrv), never by this
    // multi-threaded process, so it can't inherit a lock another thread holds.
    let (uid, gid, home) = match account(&job.user) {
        Some(a) => a,
        None => {
            let why = format!("no user {:?} in /etc/passwd", job.user);
            log::warn!("qrexec-agent: {}: {why}", job.label);
            let _ = std::io::Write::flush(&mut std::io::stdout());
            send(&mut v, MSG_DATA_STDOUT, &[])?;
            send(
                &mut v,
                MSG_DATA_STDERR,
                format!("qrexec-agent: {why}\n").as_bytes(),
            )?;
            send(&mut v, MSG_DATA_STDERR, &[])?;
            return send(&mut v, MSG_DATA_EXIT_CODE, &EXIT_PROBLEM.to_le_bytes());
        }
    };
    // As Linux's agent: the agent's environment, the job's, then the user's HOME, USER, LOGNAME.
    let mut env: Vec<(String, String)> = std::env::vars().collect();
    let extra = job
        .env
        .iter()
        .cloned()
        .chain([
            ("HOME".to_string(), home.clone()),
            ("USER".to_string(), job.user.clone()),
            ("LOGNAME".to_string(), job.user.clone()),
        ])
        .collect::<Vec<_>>();
    for (k, val) in extra {
        env.retain(|(a, _)| *a != k);
        env.push((k, val));
    }
    let spec = forksrv::Spec {
        program: job.program.clone(),
        args: job.args.clone(),
        env,
        uid: (uid != 0).then_some(uid),
        gid: (uid != 0).then_some(gid),
        cwd: std::path::Path::new(&home).is_dir().then(|| home.clone()),
    };
    if ty == MSG_JUST_EXEC {
        let r = {
            let _g = sl("just_exec_spawn");
            null3().and_then(|f| forksrv::spawn(&spec, f))
        };
        let code = match r {
            Ok(_) => 0,
            Err(e) => {
                log::warn!("qrexec-agent: {}: {e}", job.label);
                EXIT_PROBLEM
            }
        };
        log::info!("qrexec-agent: started {} (no output)", job.label);
        return send(&mut v, MSG_DATA_EXIT_CODE, &code.to_le_bytes());
    }

    let spawned = {
        let _g = sl("service_spawn");
        pipes().and_then(|(ours, theirs)| forksrv::spawn(&spec, theirs).map(|c| (c, ours)))
    };
    let (mut child, (child_stdin, child_stdout, child_stderr)) = match spawned {
        Ok(c) => c,
        Err(e) => {
            log::warn!("qrexec-agent: {}: {e}", job.label);
            send(&mut v, MSG_DATA_STDOUT, &[])?;
            send(&mut v, MSG_DATA_STDERR, &[])?;
            return send(&mut v, MSG_DATA_EXIT_CODE, &EXIT_NOT_FOUND.to_le_bytes());
        }
    };
    log::info!("qrexec-agent: running {} (pid {})", job.label, child.pid);
    let (tx, rx) = mpsc::channel();
    let (mut wake_r, wk) = waker().map_err(|e| format!("waker: {e}"))?;
    v.watch(&wake_r).map_err(|e| format!("waker: {e}"))?;
    let in_wk = wk.clone();
    pump(child_stdout, MSG_DATA_STDOUT, tx.clone(), wk.clone());
    pump(child_stderr, MSG_DATA_STDERR, tx, wk);
    // A few chunks queued for the program's stdin at most; see `held` below.
    let (in_tx, in_rx) = mpsc::sync_channel::<Vec<u8>>(4);
    let mut stdin = Some(child_stdin);
    spawn_thread(move || {
        for chunk in in_rx {
            if chunk.is_empty() {
                break;
            }
            if let Some(s) = stdin.as_mut() {
                if s.write_all(&chunk).is_err() {
                    break;
                }
            }
            in_wk.wake(); // room again: the main loop may read on
        }
        drop(stdin.take());
        in_wk.wake();
    });
    let mut in_tx = Some(in_tx);

    let mut inbuf: Vec<u8> = Vec::new();
    let mut held: Option<Vec<u8>> = None;
    let mut warned = false;
    let mut tmp = vec![0u8; CHUNK];
    let (mut out_done, mut err_done) = (false, false);
    let mut status: Option<u32> = None;
    let mut exited_at: Option<Instant> = None;
    let mut last = Instant::now();
    loop {
        let mut busy = false;
        // caller -> stdin. While the program isn't taking its input, stop reading:
        // the caller then waits on a full ring, as with Linux's agent.
        if let Some(chunk) = held.take() {
            if let Some(tx) = in_tx.as_ref() {
                match tx.try_send(chunk) {
                    Ok(()) => busy = true,
                    Err(mpsc::TrySendError::Full(c)) => held = Some(c),
                    Err(mpsc::TrySendError::Disconnected(_)) => in_tx = None,
                }
            }
        }
        if held.is_none() {
            let n = v.read(&mut tmp);
            if n > 0 {
                busy = true;
                inbuf.extend_from_slice(&tmp[..n]);
            }
        }
        while held.is_none() {
            let (t, data) = match take_msg(&mut inbuf, MAX_DATA_CHUNK) {
                Ok(Some(m)) => m,
                Ok(None) => break,
                Err(e) => {
                    child.kill();
                    return Err(format!("{}: the caller sent a {e}", job.label));
                }
            };
            if t == MSG_DATA_STDIN {
                if let Some(tx) = in_tx.as_ref() {
                    let eof = data.is_empty();
                    match tx.try_send(data) {
                        Ok(()) if eof => in_tx = None,
                        Ok(()) => {}
                        Err(mpsc::TrySendError::Full(c)) => held = Some(c),
                        Err(mpsc::TrySendError::Disconnected(_)) => in_tx = None,
                    }
                }
            } else if !warned {
                warned = true;
                log::warn!(
                    "qrexec-agent: {}: unexpected data message {t:#x} (further ones not logged)",
                    job.label
                );
            }
        }
        // stdout / stderr -> dom0
        while let Ok((t, data)) = rx.try_recv() {
            busy = true;
            if data.is_empty() {
                if t == MSG_DATA_STDOUT {
                    out_done = true
                } else {
                    err_done = true
                }
            }
            send(&mut v, t, &data)?;
        }
        if status.is_none() && out_done && err_done {
            // Output closed: the process is ending (or detached its output); wait for it,
            // as Linux's agent does, for the exit code.
            status = Some(forksrv::Child::exit_code(child.wait(), EXIT_PROBLEM));
        }
        if status.is_none() {
            if let Some(c) = child.try_wait() {
                status = Some(forksrv::Child::exit_code(c, EXIT_PROBLEM));
            }
        }
        // Once the process has exited, programs it left running in the background (qvm-run
        // without -p sends "command& exit") don't hold the call open: end its output after a
        // short grace, as Linux's agent does, so qvm-run returns.
        if status.is_some() && exited_at.is_none() {
            exited_at = Some(Instant::now());
        }
        if let Some(t) = exited_at {
            if !(out_done && err_done) && t.elapsed() > Duration::from_millis(200) {
                if !out_done {
                    send(&mut v, MSG_DATA_STDOUT, &[])?;
                    out_done = true;
                }
                if !err_done {
                    send(&mut v, MSG_DATA_STDERR, &[])?;
                    err_done = true;
                }
            }
        }
        if let (Some(code), true, true) = (status, out_done, err_done) {
            send(&mut v, MSG_DATA_EXIT_CODE, &code.to_le_bytes())?;
            log::info!("qrexec-agent: {} exited with {code}", job.label);
            return Ok(());
        }
        if v.peer_state() == 0 {
            child.kill();
            return Err("dom0 closed the data channel".into());
        }
        if busy {
            last = Instant::now();
        } else {
            if last.elapsed() > Duration::from_secs(1) {
                v.notify_peer();
                last = Instant::now();
            }
            // Sleep until dom0 writes, the child produces output, or 1 s passes.
            wake_r.drain();
            v.wait(Duration::from_secs(1));
        }
    }
}

/// Read one MSG_TRIGGER_SERVICE4 request from a local client: (target, service).
fn read_trigger(s: &mut UnixStream) -> Result<(String, String), String> {
    let mut h = [0u8; 8];
    s.read_exact(&mut h).map_err(|e| e.to_string())?;
    let (t, l) = (u32_at(&h, 0), u32_at(&h, 4) as usize);
    if t != MSG_TRIGGER_SERVICE4 || l <= 160 || l > 160 + 65000 {
        return Err(format!("bad request (type {t:#x}, {l} bytes)"));
    }
    let mut b = vec![0u8; l];
    s.read_exact(&mut b).map_err(|e| e.to_string())?;
    let cstr =
        |x: &[u8]| String::from_utf8_lossy(x.split(|&c| c == 0).next().unwrap_or(&[])).to_string();
    let target = cstr(&b[64..128]);
    let service = cstr(&b[160..]);
    if target.is_empty() || service.is_empty() {
        return Err("empty target or service".into());
    }
    Ok((target, service))
}

/// Accept local qrexec-client-vm connections and hand their requests to the main loop.
fn listen(tx: mpsc::Sender<(String, String, UnixStream)>, wk: Waker) {
    let _ = std::fs::create_dir_all("/var/run/qubes");
    let _ = std::fs::set_permissions("/var/run/qubes", std::fs::Permissions::from_mode(0o755));
    let _ = std::fs::remove_file(TRIGGER_PATH);
    let l = match UnixListener::bind(TRIGGER_PATH) {
        Ok(l) => {
            // any local user may ask; dom0's policy decides (as on Linux)
            let _ = std::fs::set_permissions(TRIGGER_PATH, std::fs::Permissions::from_mode(0o666));
            l
        }
        Err(e) => {
            log::warn!("qrexec-agent: no calls from this qube: socket {TRIGGER_PATH}: {e}");
            return;
        }
    };
    log::info!("qrexec-agent: accepting calls from this qube at {TRIGGER_PATH}");
    for s in l.incoming() {
        let Ok(mut s) = s else { continue };
        let tx = tx.clone();
        let wk = wk.clone();
        spawn_thread(move || match read_trigger(&mut s) {
            Ok((target, service)) => {
                let _ = tx.send((target, service, s));
                wk.wake();
            }
            Err(e) => log::warn!("qrexec-agent: local request: {e}"),
        });
    }
}

/// A call from this qube that dom0 allowed: serve the data vchan for `domain`,
/// exchange MSG_HELLO, tell the client {domain, port}, then pass the qrexec
/// messages through unchanged both ways until either side is done.

/// hardening diag : where each open relay is. A watchdog thread logs every relay
/// open for more than 30 s, with the call it is in, every 15 s.
static RELAYS: Mutex<Option<HashMap<String, (Instant, &'static str)>>> = Mutex::new(None);

fn ph(ident: &str, at: &'static str) {
    let mut g = RELAYS.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    if at == "gone" {
        m.remove(ident);
    } else {
        let t = m.get(ident).map(|x| x.0).unwrap_or_else(Instant::now);
        m.insert(ident.to_string(), (t, at));
    }
}

fn relay_watchdog() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        thread::spawn(|| loop {
            thread::sleep(Duration::from_secs(15));
            if let Some((tag, t)) = *SPAWN_HOLDER.lock().unwrap_or_else(|e| e.into_inner()) {
                if t.elapsed().as_secs() >= 10 {
                    log::warn!("qrexec-agent: SPAWN_LOCK held by {tag} for {} s", t.elapsed().as_secs());
                }
            }
            let g = RELAYS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(m) = g.as_ref() {
                for (k, (t, at)) in m.iter() {
                    if t.elapsed().as_secs() >= 30 {
                        log::warn!("qrexec-agent: {k}: relay open {} s, in {at}", t.elapsed().as_secs());
                    }
                }
            }
        });
    });
}

fn relay(domain: u32, port: u32, s: UnixStream, ident: &str) -> Result<(), String> {
    relay_watchdog();
    ph(ident, "start");
    // hardening diag : every relay logs how it ended and how long it took,
    // and a relay still running after 30 s logs its state every 30 s.
    let t0 = Instant::now();
    let r = relay_inner(domain, port, s, ident, t0);
    ph(ident, "gone");
    log::info!("qrexec-agent: {ident}: relay end after {} ms: {}", t0.elapsed().as_millis(), match &r { Ok(w) => w.to_string(), Err(e) => format!("error {e}") });
    r.map(|_| ())
}

fn relay_inner(domain: u32, port: u32, mut s: UnixStream, ident: &str, t0: Instant) -> Result<&'static str, String> {
    let made = {
        let _g = sl("vchan_server");
        Vchan::server(
            domain as u16,
            &format!("data/vchan/{domain}/{port}"),
            65536,
            65536,
        )
    };
    let mut v = made.map_err(|e| format!("data channel: {e}"))?;
    ph(ident, "wait_connected");
    if !v.wait_connected(Duration::from_secs(120)) {
        return Err("the service side never connected".into());
    }
    ph(ident, "handshake");
    handshake(&mut v, "data")?;
    let mut p = domain.to_le_bytes().to_vec();
    p.extend_from_slice(&port.to_le_bytes());
    ph(ident, "client hello");
    s.write_all(&p).map_err(|e| format!("client: {e}"))?;
    ph(ident, "after hello: waker");
    let (mut wake_r, wk) = waker().map_err(|e| format!("waker: {e}"))?;
    ph(ident, "after waker: watch");
    v.watch(&wake_r).map_err(|e| format!("waker: {e}"))?;
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    ph(ident, "after watch: try_clone");
    let mut sr = s.try_clone().map_err(|e| format!("client: {e}"))?;
    ph(ident, "spawn: waiting SPAWN_LOCK");
    let spawn_guard = sl("relay_reader_spawn");
    ph(ident, "spawn: thread::spawn");
    thread::spawn(move || {
        let mut b = vec![0u8; CHUNK];
        loop {
            match sr.read(&mut b) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(Vec::new());
                    wk.wake();
                    return;
                }
                Ok(n) => {
                    if tx.send(b[..n].to_vec()).is_err() {
                        return;
                    }
                    wk.wake();
                }
            }
        }
    });
    drop(spawn_guard);
    ph(ident, "after spawn_thread");
    let mut buf = vec![0u8; 65536];
    let mut last = Instant::now();
    loop {
        let mut busy = false;
        ph(ident, "v.read");
        let n = v.read(&mut buf);
        if n > 0 {
            busy = true;
            ph(ident, "client write");
            if s.write_all(&buf[..n]).is_err() {
                return Ok("client write failed");
            }
        }
        while let Ok(chunk) = rx.try_recv() {
            busy = true;
            if chunk.is_empty() {
                return Ok("client done");
            }
            ph(ident, "v.send");
            v.send(&chunk, Duration::from_secs(60))
                .map_err(|e| e.to_string())?;
        }
        if v.peer_state() == 0 && v.data_ready() == 0 {
            return Ok("service done");
        }
        if busy {
            last = Instant::now();
        } else {
            if last.elapsed() > Duration::from_secs(1) {
                if t0.elapsed().as_secs() >= 30 && t0.elapsed().as_secs() % 30 == 0 {
                    log::warn!("qrexec-agent: {ident}: relay still open after {} s: peer_state {} data_ready {}", t0.elapsed().as_secs(), v.peer_state(), v.data_ready());
                }
                v.notify_peer();
                last = Instant::now();
            }
            wake_r.drain();
            ph(ident, "v.wait");
            v.wait(Duration::from_secs(1));
        }
    }
}

fn padded(s: &str, n: usize) -> Vec<u8> {
    let mut v = s.as_bytes()[..s.len().min(n - 1)].to_vec();
    v.resize(n, 0);
    v
}

fn main() {
    // the fork server, before logging or anything else can start a thread.
    let fork_server = forksrv::start();
    common::setup_logging(
        "xen",
        "qrexec-agent",
        "qrexec-agent",
        common::output_level(),
        common::file_level(),
    );
    common::init();
    match &fork_server {
        Ok(()) => log::info!("qrexec-agent: fork server started; services are forked by it"),
        Err(e) => log::error!("qrexec-agent: no fork server ({e}); services can't be started"),
    }
    let own: u32 = match xs_read("domid").ok().and_then(|d| d.parse().ok()) {
        Some(d) => d,
        None => {
            log::error!("qrexec-agent: no domid in xenstore, not on Xen?");
            return;
        }
    };
    let mut ctrl = match Vchan::server(0, &format!("data/vchan/0/{CTRL_PORT}"), 4096, 4096) {
        Ok(v) => v,
        Err(e) => {
            log::error!("qrexec-agent: offering the control channel failed: {e}");
            return;
        }
    };
    log::info!("qrexec-agent: control channel offered at data/vchan/0/{CTRL_PORT}, waiting for dom0's qrexec-daemon");
    while !ctrl.wait_connected(Duration::from_secs(3600)) {}
    let version = match handshake(&mut ctrl, "control") {
        Ok(v) => v,
        Err(e) => {
            log::error!("qrexec-agent: {e}");
            return;
        }
    };
    log::info!("qrexec-agent: connected to dom0's qrexec-daemon (protocol {version})");

    let (done_tx, done_rx) = mpsc::channel::<(u32, u32)>();
    let (trig_tx, trig_rx) = mpsc::channel::<(String, String, UnixStream)>();
    let (mut wake_r, wk) = match waker() {
        Ok(w) => w,
        Err(e) => {
            log::warn!("qrexec-agent: waker: {e}");
            return;
        }
    };
    if let Err(e) = ctrl.watch(&wake_r) {
        log::error!("qrexec-agent: {e}");
    }
    let lwk = wk.clone();
    spawn_thread(move || listen(trig_tx, lwk));
    // Diagnostic for the call stall: a ticker wakes the main loop every
    // second through the waker pipe, so a lost event-channel wakeup or a missed timer can't
    // leave it asleep for good. It also logs a heartbeat every 30 s to show the loop runs.
    let twk = wk.clone();
    spawn_thread(move || loop {
        thread::sleep(Duration::from_secs(1));
        twk.wake();
    });
    let mut beats = 0u64;
    let mut last_beat = Instant::now();
    let mut pending: HashMap<String, UnixStream> = HashMap::new();
    let mut next_id = 1u32;
    let mut hbuf = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut last = Instant::now();
    loop {
        let n = ctrl.read(&mut tmp);
        if n > 0 {
            last = Instant::now();
            hbuf.extend_from_slice(&tmp[..n]);
        }
        while hbuf.len() >= 8 {
            let (t, l) = (u32_at(&hbuf, 0), u32_at(&hbuf, 4) as usize);
            if hbuf.len() < 8 + l {
                break;
            }
            let body = hbuf[8..8 + l].to_vec();
            hbuf.drain(..8 + l);
            match t {
                MSG_EXEC_CMDLINE | MSG_JUST_EXEC if l > 8 => {
                    let (domain, port) = (u32_at(&body, 0), u32_at(&body, 4));
                    let cmdline = String::from_utf8_lossy(&body[8..])
                        .trim_end_matches('\0')
                        .to_string();
                    log::info!(
                        "qrexec-agent: request from domain {domain}, port {port}: {cmdline}"
                    );
                    let tx = done_tx.clone();
                    let wk = wk.clone();
                    spawn_thread(move || {
                        if let Err(e) = data_connection(own, t, domain, port, cmdline) {
                            log::warn!("qrexec-agent: {e}");
                        }
                        let _ = tx.send((domain, port));
                        wk.wake();
                    });
                }
                MSG_SERVICE_CONNECT if l > 8 => {
                    let (domain, port) = (u32_at(&body, 0), u32_at(&body, 4));
                    let ident = String::from_utf8_lossy(&body[8..])
                        .trim_end_matches('\0')
                        .to_string();
                    match pending.remove(&ident) {
                        Some(s) => {
                            log::info!("qrexec-agent: {ident} allowed: data channel to domain {domain}, port {port}");
                            let tx = done_tx.clone();
                            let wk = wk.clone();
                            // The agent serves the data channel (only root may use the Xen
                            // interfaces) and relays its messages to and from the client.
                            spawn_thread(move || {
                                if let Err(e) = relay(domain, port, s, &ident) {
                                    log::warn!("qrexec-agent: {ident}: {e}");
                                }
                                let _ = tx.send((domain, port));
                                wk.wake();
                            });
                        }
                        None => log::warn!("qrexec-agent: MSG_SERVICE_CONNECT for unknown {ident}"),
                    }
                }
                MSG_SERVICE_REFUSED if l >= 32 => {
                    let ident = String::from_utf8_lossy(&body[..32])
                        .trim_end_matches('\0')
                        .to_string();
                    log::info!("qrexec-agent: {ident} refused by dom0");
                    pending.remove(&ident);
                }
                _ => log::warn!("qrexec-agent: unknown control message {t:#x} ({l} bytes)"),
            }
        }
        while let Ok((target, service, s)) = trig_rx.try_recv() {
            let ident = format!("SOCKET{next_id}");
            next_id += 1;
            log::info!("qrexec-agent: {ident}: call {service} on {target}");
            let mut p = padded(&target, 64);
            p.extend_from_slice(&padded(&ident, 32));
            p.extend_from_slice(service.as_bytes());
            p.push(0);
            match send(&mut ctrl, MSG_TRIGGER_SERVICE3, &p) {
                Ok(()) => {
                    pending.insert(ident, s);
                }
                Err(e) => log::warn!("qrexec-agent: control channel: {e}"),
            }
        }
        while let Ok((domain, port)) = done_rx.try_recv() {
            let mut p = domain.to_le_bytes().to_vec();
            p.extend_from_slice(&port.to_le_bytes());
            if let Err(e) = send(&mut ctrl, MSG_CONNECTION_TERMINATED, &p) {
                log::error!("qrexec-agent: control channel: {e}");
            }
        }
        beats += 1;
        if last_beat.elapsed() > Duration::from_secs(30) {
            log::info!("qrexec-agent: main loop alive ({beats} turns, {} pending)", pending.len());
            last_beat = Instant::now();
        }
        if ctrl.peer_state() == 0 {
            log::warn!("qrexec-agent: dom0's qrexec-daemon closed the control channel");
            return;
        }
        if n == 0 && hbuf.len() < 8 {
            if last.elapsed() > Duration::from_secs(1) {
                ctrl.notify_peer();
                last = Instant::now();
            }
            // Sleep until dom0 writes or a local thread has news (a finished data
            // connection, a call from this qube); 2 s at most.
            wake_r.drain();
            ctrl.wait(Duration::from_secs(2));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(ty: u32, data: &[u8]) -> Vec<u8> {
        let mut v = hdr(ty, data.len() as u32).to_vec();
        v.extend_from_slice(data);
        v
    }

    // a caller's claimed length is checked as soon as the header is in.
    #[test]
    fn take_msg_refuses_a_huge_header_at_once() {
        let mut b = hdr(0x190, u32::MAX).to_vec();
        assert!(take_msg(&mut b, MAX_DATA_CHUNK).is_err());
    }

    #[test]
    fn take_msg_takes_exactly_the_maximum_and_refuses_one_more() {
        let mut b = msg(0x190, &vec![7u8; MAX_DATA_CHUNK]);
        let (t, d) = take_msg(&mut b, MAX_DATA_CHUNK).unwrap().unwrap();
        assert_eq!((t, d.len(), b.len()), (0x190, MAX_DATA_CHUNK, 0));
        let mut b = hdr(0x190, (MAX_DATA_CHUNK + 1) as u32).to_vec();
        assert!(take_msg(&mut b, MAX_DATA_CHUNK).is_err());
    }

    #[test]
    fn take_msg_waits_for_a_whole_message_fed_byte_by_byte() {
        let whole = [msg(0x190, b"abc"), msg(0x191, b"")].concat();
        let (mut b, mut got) = (Vec::new(), Vec::new());
        for x in whole {
            b.push(x);
            while let Some(m) = take_msg(&mut b, MAX_DATA_CHUNK).unwrap() {
                got.push(m);
            }
        }
        assert_eq!(got, vec![(0x190, b"abc".to_vec()), (0x191, vec![])]);
        assert!(b.is_empty());
    }

    #[test]
    fn take_msg_waits_on_empty_and_partial_buffers() {
        assert_eq!(take_msg(&mut Vec::new(), 16).unwrap(), None);
        let mut b = msg(1, b"0123456789")[..12].to_vec();
        assert_eq!(take_msg(&mut b, 16).unwrap(), None);
        assert_eq!(b.len(), 12);
    }

    #[test]
    fn parse_refuses_slashes_in_service_name_and_argument() {
        for c in [
            "user:QUBESRPC ../x dom0",
            "user:QUBESRPC a/b dom0",
            "user:QUBESRPC qubes.Filecopy+../../etc dom0",
            "user:QUBESRPC +arg dom0",
            "user:QUBESRPC  dom0",
        ] {
            assert_eq!(parse(c).err().map(|e| e.0), Some(EXIT_PROBLEM), "{c}");
        }
        assert_eq!(parse("no-user-here").err().map(|e| e.0), Some(EXIT_PROBLEM));
    }

    #[test]
    fn parse_runs_a_plain_command_line_with_sh() {
        let j = parse("root:nogui:echo hi").unwrap();
        assert_eq!(
            (j.user.as_str(), j.program.as_str()),
            ("root", "/usr/bin/sh")
        );
        assert_eq!(j.args, vec!["-c".to_string(), "echo hi".to_string()]);
    }
}
