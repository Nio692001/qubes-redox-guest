//! qubes-updates-proxy-forwarder: how a template with no network reaches the
//! update proxy, as on Linux (qubes-core-agent-linux's
//! qubes-updates-proxy-forwarder.socket): it listens on 127.0.0.1:8082 and
//! carries each connection over `qrexec-client-vm @default qubes.UpdatesProxy`.
//! dom0's policy picks the qube that runs the proxy (normally the net qube).
//! Runs only where the qvm-service updates-proxy-setup is on, which Qubes sets
//! for templates.
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

const SERVICE: &str = "/var/run/qubes-service/updates-proxy-setup";

fn carry(mut sock: TcpStream) {
    let mut child = match Command::new("qrexec-client-vm")
        .arg("@default")
        .arg("qubes.UpdatesProxy")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("qubes-updates-proxy-forwarder: qrexec-client-vm: {e}");
            return;
        }
    };
    let mut to_child = child.stdin.take().unwrap();
    let mut from_child = child.stdout.take().unwrap();
    let mut sock_in = match sock.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let up = thread::spawn(move || {
        let mut b = [0u8; 16384];
        loop {
            match sock_in.read(&mut b) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if to_child.write_all(&b[..n]).is_err() {
                        break;
                    }
                }
            }
        }
        drop(to_child); // EOF to the proxy side
    });
    let mut b = [0u8; 16384];
    loop {
        match from_child.read(&mut b) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if sock.write_all(&b[..n]).is_err() {
                    break;
                }
            }
        }
    }
    let _ = sock.shutdown(Shutdown::Both);
    let _ = up.join();
    let _ = child.wait();
}

/// Check `path` once a second for up to `secs` seconds.
fn wait_for(path: &str, secs: u32) {
    use std::fs::OpenOptions;
    use std::os::fd::AsRawFd;
    let Ok(mut timer) = OpenOptions::new()
        .read(true)
        .write(true)
        .open(format!("/scheme/time/{}", syscall::flag::CLOCK_MONOTONIC))
    else {
        return;
    };
    let Ok(mut queue) = event::EventQueue::<usize>::new() else {
        return;
    };
    if queue
        .subscribe(timer.as_raw_fd() as usize, 0, event::EventFlags::READ)
        .is_err()
    {
        return;
    }
    for _ in 0..secs {
        let mut t = syscall::data::TimeSpec::default();
        if timer.read(&mut t).is_err() {
            return;
        }
        t.tv_sec += 1;
        let _ = timer.write(&t);
        let _ = queue.next();
        if Path::new(path).exists() {
            return;
        }
    }
}

fn main() {
    // qubesdb-agent writes the service switches shortly after boot. Wait on a
    // timer through an event queue (thread::sleep was seen not to wake here).
    if !Path::new(SERVICE).exists() {
        wait_for(SERVICE, 30);
    }
    if !Path::new(SERVICE).exists() {
        println!(
            "qubes-updates-proxy-forwarder: service updates-proxy-setup is off; not listening"
        );
        return;
    }
    let listener = match TcpListener::bind("127.0.0.1:8082") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("qubes-updates-proxy-forwarder: 127.0.0.1:8082: {e}");
            return;
        }
    };
    println!("qubes-updates-proxy-forwarder: listening on 127.0.0.1:8082 (qubes.UpdatesProxy)");
    for conn in listener.incoming() {
        match conn {
            Ok(s) => {
                thread::spawn(move || carry(s));
            }
            Err(e) => eprintln!("qubes-updates-proxy-forwarder: accept: {e}"),
        }
    }
}
