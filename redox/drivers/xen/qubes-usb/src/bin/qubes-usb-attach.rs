//! qubes.USBAttach for a Redox qube (as qubes-usb-proxy's qubes.USBAttach on Linux).
//!
//! dom0 runs it as root with "<backend qube> <device id>" on stdin when you attach a USB
//! device to this qube. It calls qubes.USB+<device id> in the backend (sys-usb) through
//! qrexec-client-vm, with qubes-usb-import at this end of the link, and waits until that
//! reports the device ready (exit 0) or failed (exit 1, the reason on stderr). The import
//! keeps running for as long as the device stays attached.
use std::io::{self, BufRead};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn safe(s: &str) -> bool {
    !s.is_empty()
        && s.len() < 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

fn main() {
    let mut line = String::new();
    let _ = io::stdin().lock().read_line(&mut line);
    let mut parts = line.split_whitespace();
    let (Some(backend), Some(busid)) = (parts.next(), parts.next()) else {
        eprintln!("qubes.USBAttach: expected \"<backend qube> <device id>\" on stdin");
        std::process::exit(1);
    };
    if !safe(backend) || !safe(busid) {
        eprintln!("qubes.USBAttach: invalid backend or device id");
        std::process::exit(1);
    }
    let _ = std::fs::create_dir_all("/var/run/qubes");
    let state = format!("/var/run/qubes/usb-import-{backend}-{busid}.state");
    let _ = std::fs::remove_file(&state);
    let mut child = match Command::new("/usr/bin/qrexec-client-vm")
        .args([
            backend,
            &format!("qubes.USB+{busid}"),
            "/usr/bin/qubes-usb-import",
            &state,
            backend,
            busid,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("qubes.USBAttach: cannot start qrexec-client-vm: {e}");
            std::process::exit(1);
        }
    };
    let start = Instant::now();
    loop {
        if let Ok(s) = std::fs::read_to_string(&state) {
            if let Some(rest) = s.strip_prefix("ok") {
                println!("attached:{}", rest.trim_end());
                std::process::exit(0);
            }
            if let Some(rest) = s.strip_prefix("error") {
                eprintln!("qubes.USBAttach: {}", rest.trim());
                std::process::exit(1);
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            eprintln!("qubes.USBAttach: the link to {backend} ended before the device was ready ({status})");
            std::process::exit(status.code().filter(|c| *c != 0).unwrap_or(1));
        }
        if start.elapsed() > Duration::from_secs(30) {
            eprintln!("qubes.USBAttach: device not ready after 30 s");
            let _ = child.kill();
            std::process::exit(1);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
