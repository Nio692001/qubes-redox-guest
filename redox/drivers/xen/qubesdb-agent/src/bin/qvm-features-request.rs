//! qvm-features-request KEY=VALUE... [--commit]: tell dom0 what this qube is and supports.
//!
//! As on Linux: each KEY=VALUE is written to dom0's qubesdb as /features-request/KEY (through
//! qubesdb-agent's outbox, root only), and --commit calls dom0's qubes.FeaturesRequest, which
//! reads the requests as untrusted input and decides which features to set.
use std::process::{exit, Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

const OUTBOX: &str = "/var/run/qubes/qdb-out";

fn main() {
    let mut commit = false;
    let mut rc = 0;
    for (i, a) in env::args().skip(1).enumerate() {
        if a == "--commit" {
            commit = true;
            continue;
        }
        let Some((k, v)) = a.split_once('=') else {
            eprintln!("usage: qvm-features-request KEY=VALUE... [--commit]");
            exit(2);
        };
        let id = format!("{OUTBOX}/{}-{i}", std::process::id());
        let res = format!("{id}.res");
        if fs::write(format!("{id}.tmp"), format!("/features-request/{k}\n{v}"))
            .and_then(|()| fs::rename(format!("{id}.tmp"), format!("{id}.req")))
            .is_err()
        {
            eprintln!("qvm-features-request: cannot write to {OUTBOX} (root only; is qubesdb-agent running?)");
            exit(1);
        }
        let start = Instant::now();
        let answer = loop {
            if let Ok(s) = fs::read_to_string(&res) {
                if s.ends_with('\n') {
                    let _ = fs::remove_file(&res);
                    break s.trim().to_string();
                }
            }
            if start.elapsed() > Duration::from_secs(15) {
                break "no answer from qubesdb-agent".to_string();
            }
            thread::sleep(Duration::from_millis(50));
        };
        if answer != "ok" {
            eprintln!("qvm-features-request: {k}: {answer}");
            rc = 1;
        }
    }
    if commit {
        let st = Command::new("/usr/bin/qrexec-client-vm")
            .args(["dom0", "qubes.FeaturesRequest"])
            .stdin(Stdio::null())
            .status();
        match st {
            Ok(s) if s.success() => {}
            Ok(s) => {
                eprintln!("qvm-features-request: qubes.FeaturesRequest to dom0: {s}");
                rc = 1;
            }
            Err(e) => {
                eprintln!("qvm-features-request: qrexec-client-vm: {e}");
                rc = 1;
            }
        }
    }
    exit(rc);
}
