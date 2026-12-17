//! Stage 4 check: a vchan with dom0 carrying data both ways.
//!   vchan-test server <domid> <path>   offer the channel (dom0: vchan-socket-proxy -m client)
//!   vchan-test client <domid> <path>   connect (dom0: vchan-socket-proxy -m server)
//! It sends a greeting line, waits for a line back, answers it, then sends
//! 256 KiB (byte i % 251) and closes.
use std::time::{Duration, Instant};

use xen_vchan::Vchan;

fn main() {
    common::init();
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        eprintln!("usage: vchan-test server|client <domid> <path>");
        std::process::exit(2);
    }
    let domid: u16 = a[2].parse().expect("domid");
    let path = &a[3];
    let t0 = Instant::now();
    let mut v = match a[1].as_str() {
        "server" => {
            let mut v = Vchan::server(domid, path, 1024, 2048).expect("vchan server");
            println!(
                "vchan-test: server offered at {path} (event channel {}), waiting for d{domid}",
                v.port
            );
            if !v.wait_connected(Duration::from_secs(120)) {
                println!("vchan-test: no client after 120 s");
                return;
            }
            v
        }
        _ => {
            let mut v = None;
            while t0.elapsed() < Duration::from_secs(120) {
                match Vchan::client(domid, path) {
                    Ok(c) => {
                        v = Some(c);
                        break;
                    }
                    Err(_) => std::thread::sleep(Duration::from_secs(1)),
                }
            }
            let Some(v) = v else {
                println!("vchan-test: no server at {path} after 120 s");
                return;
            };
            println!(
                "vchan-test: client connected to {path} (event channel {})",
                v.port
            );
            v
        }
    };
    println!("vchan-test: connected after {:?}", t0.elapsed());
    v.send(b"hello from Redox over vchan\n", Duration::from_secs(10))
        .expect("send greeting");
    let mut line = Vec::new();
    let mut b = [0u8; 256];
    let start = Instant::now();
    while !line.contains(&b'\n') && start.elapsed() < Duration::from_secs(60) {
        let n = v.read(&mut b);
        if n == 0 {
            if v.peer_state() == 0 {
                break;
            }
            v.wait(Duration::from_millis(200));
        }
        line.extend_from_slice(&b[..n]);
    }
    let line = String::from_utf8_lossy(&line).trim_end().to_string();
    println!("vchan-test: dom0 said {line:?}");
    v.send(
        format!("redox got: {line}\n").as_bytes(),
        Duration::from_secs(10),
    )
    .expect("send reply");
    let data: Vec<u8> = (0..256 * 1024).map(|i| (i % 251) as u8).collect();
    let t = Instant::now();
    match v.send(&data, Duration::from_secs(60)) {
        Ok(()) => println!(
            "vchan-test: sent {} bytes (byte sum {}) in {:?}",
            data.len(),
            data.iter().map(|&x| x as u64).sum::<u64>(),
            t.elapsed()
        ),
        Err(e) => println!("vchan-test: bulk send failed: {e}"),
    }
    // let the reader drain before closing
    let t = Instant::now();
    while v.buffer_space() < 2048 && v.peer_state() == 1 && t.elapsed() < Duration::from_secs(10) {
        v.wait(Duration::from_millis(200));
    }
    println!("vchan-test: done");
}
