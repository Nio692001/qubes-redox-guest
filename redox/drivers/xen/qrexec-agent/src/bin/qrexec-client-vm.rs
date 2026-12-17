//! qrexec-client-vm: call a Qubes RPC service from this Redox qube .
//!
//! Usage: qrexec-client-vm <target qube> <service>[+arg] [local program [args]]
//! Without a local program, stdin goes to the service and the service's output
//! to stdout; with one, the program's stdout goes to the service and the
//! service's output to the program's stdin (as Linux's qrexec-client-vm).
//!
//! The request goes to qrexec-agent over /var/run/qubes/qrexec-agent
//! (MSG_TRIGGER_SERVICE4, Linux's format). If dom0's policy allows it, the agent
//! serves the data vchan itself, answers {domain u32, port u32} and from then on
//! passes qrexec messages through: this program sends MSG_DATA_STDIN (length 0
//! = end) and receives MSG_DATA_STDOUT / STDERR and MSG_DATA_EXIT_CODE, which
//! becomes its own exit code. So it needs no access to the Xen interfaces and
//! runs as any user. Refused: exit 126.
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::thread;

const MSG_TRIGGER_SERVICE4: u32 = 0x213;
const MSG_DATA_STDIN: u32 = 0x190;
const MSG_DATA_STDOUT: u32 = 0x191;
const MSG_DATA_STDERR: u32 = 0x192;
const MSG_DATA_EXIT_CODE: u32 = 0x193;
const CHUNK: usize = 4096;

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn msg(ty: u32, data: &[u8]) -> Vec<u8> {
    let mut m = ty.to_le_bytes().to_vec();
    m.extend_from_slice(&(data.len() as u32).to_le_bytes());
    m.extend_from_slice(data);
    m
}

fn padded(s: &str, n: usize) -> Vec<u8> {
    let mut v = s.as_bytes()[..s.len().min(n - 1)].to_vec();
    v.resize(n, 0);
    v
}

fn die(code: i32, m: impl std::fmt::Display) -> ! {
    eprintln!("qrexec-client-vm: {m}");
    std::process::exit(code)
}

/// Send everything from `r` as MSG_DATA_STDIN, then the end marker.
fn feed(mut r: impl Read, mut sock: UnixStream) {
    let mut b = vec![0u8; CHUNK];
    loop {
        match r.read(&mut b) {
            Ok(0) | Err(_) => {
                let _ = sock.write_all(&msg(MSG_DATA_STDIN, &[]));
                return;
            }
            Ok(n) => {
                if sock.write_all(&msg(MSG_DATA_STDIN, &b[..n])).is_err() {
                    return;
                }
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        die(
            2,
            "usage: qrexec-client-vm <target> <service>[+arg] [local program [args]]",
        );
    }
    let (target, service) = (args[1].replace('$', "@"), &args[2]);
    let local: Vec<String> = args[3..].to_vec();

    let mut sock = UnixStream::connect("/var/run/qubes/qrexec-agent")
        .unwrap_or_else(|e| die(1, format!("connect to the agent: {e}")));
    let mut p = padded("", 64);
    p.extend_from_slice(&padded(&target, 64));
    p.extend_from_slice(&padded("SOCKET", 32));
    p.extend_from_slice(service.as_bytes());
    p.push(0);
    sock.write_all(&msg(MSG_TRIGGER_SERVICE4, &p))
        .unwrap_or_else(|e| die(1, format!("write to the agent: {e}")));
    let mut ep = [0u8; 8];
    let mut got = 0;
    while got < 8 {
        match sock.read(&mut ep[got..]) {
            Ok(0) => die(126, "Request refused"),
            Ok(n) => got += n,
            Err(e) => die(1, format!("read from the agent: {e}")),
        }
    }

    let ws = sock.try_clone().unwrap_or_else(|e| die(1, e));
    let mut child = None;
    let mut out: Box<dyn Write> = if local.is_empty() {
        thread::spawn(move || feed(std::io::stdin(), ws));
        Box::new(std::io::stdout())
    } else {
        let mut c = Command::new(&local[0])
            .args(&local[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| die(1, format!("{}: {e}", local[0])));
        let so = c.stdout.take().unwrap();
        thread::spawn(move || feed(so, ws));
        let si = c.stdin.take().unwrap();
        child = Some(c);
        Box::new(si)
    };

    let mut h = [0u8; 8];
    loop {
        if sock.read_exact(&mut h).is_err() {
            die(
                1,
                "the service side closed the channel without an exit code",
            );
        }
        let (t, l) = (u32_at(&h, 0), u32_at(&h, 4) as usize);
        if l > 1 << 20 {
            die(1, format!("message of {l} bytes"));
        }
        let mut data = vec![0u8; l];
        if sock.read_exact(&mut data).is_err() {
            die(1, "the service side closed the channel in a message");
        }
        match t {
            MSG_DATA_STDOUT if data.is_empty() => out = Box::new(std::io::sink()),
            MSG_DATA_STDOUT => {
                let _ = out.write_all(&data);
                let _ = out.flush();
            }
            MSG_DATA_STDERR => {
                let _ = std::io::stderr().write_all(&data);
            }
            MSG_DATA_EXIT_CODE if l >= 4 => {
                drop(out);
                if let Some(mut c) = child {
                    let _ = c.wait();
                }
                std::process::exit(u32_at(&data, 0) as i32);
            }
            _ => {}
        }
    }
}
