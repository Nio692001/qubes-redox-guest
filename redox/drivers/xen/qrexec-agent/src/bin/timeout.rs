//! timeout: run a command with a time limit.
//!
//! A small subset of GNU timeout(1), for Redox images, which have none:
//!   timeout [-s SIGNAL] [-k DURATION] DURATION COMMAND [ARG]...
//! The command runs in its own process group; when DURATION passes, SIGNAL
//! (default TERM) goes to the whole group, and with -k a KILL follows after
//! that second DURATION. Exit status as GNU: 124 when the limit was reached,
//! 125 for a usage error, 126 when COMMAND can't run, 127 when it isn't found,
//! otherwise COMMAND's own status (128+N if a signal N ended it).
//! DURATION is a number (fractions allowed) with an optional s, m, h or d.

use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{exit, Command};
use std::thread::sleep;
use std::time::{Duration, Instant};

fn usage(msg: &str) -> ! {
    eprintln!("timeout: {msg}");
    eprintln!("usage: timeout [-s SIGNAL] [-k DURATION] DURATION COMMAND [ARG]...");
    exit(125)
}

fn duration(untrusted_s: &str) -> Option<Duration> {
    let (num, mult) = match untrusted_s.chars().last()? {
        's' => (&untrusted_s[..untrusted_s.len() - 1], 1.0),
        'm' => (&untrusted_s[..untrusted_s.len() - 1], 60.0),
        'h' => (&untrusted_s[..untrusted_s.len() - 1], 3600.0),
        'd' => (&untrusted_s[..untrusted_s.len() - 1], 86400.0),
        _ => (untrusted_s, 1.0),
    };
    let v: f64 = num.parse().ok()?;
    if !v.is_finite() || v < 0.0 || v * mult > 1e9 {
        return None;
    }
    Some(Duration::from_secs_f64(v * mult))
}

fn signal(untrusted_s: &str) -> Option<i32> {
    let n = untrusted_s.trim_start_matches("SIG");
    Some(match n {
        "TERM" => libc::SIGTERM,
        "KILL" => libc::SIGKILL,
        "INT" => libc::SIGINT,
        "HUP" => libc::SIGHUP,
        "QUIT" => libc::SIGQUIT,
        "USR1" => libc::SIGUSR1,
        "USR2" => libc::SIGUSR2,
        _ => {
            let v: i32 = n.parse().ok()?;
            if (1..64).contains(&v) {
                v
            } else {
                return None;
            }
        }
    })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    let mut sig = libc::SIGTERM;
    let mut kill_after: Option<Duration> = None;
    while i < args.len() && args[i].starts_with('-') && args[i] != "-" {
        match args[i].as_str() {
            "-s" | "--signal" => {
                i += 1;
                sig = args.get(i).and_then(|s| signal(s)).unwrap_or_else(|| usage("bad signal"));
            }
            "-k" | "--kill-after" => {
                i += 1;
                kill_after = Some(args.get(i).and_then(|s| duration(s)).unwrap_or_else(|| usage("bad kill-after duration")));
            }
            "--" => {
                i += 1;
                break;
            }
            other => usage(&format!("unknown option {other}")),
        }
        i += 1;
    }
    let limit = args.get(i).and_then(|s| duration(s)).unwrap_or_else(|| usage("missing or bad DURATION"));
    let cmd = args.get(i + 1).unwrap_or_else(|| usage("missing COMMAND"));

    let mut child = match Command::new(cmd).args(&args[i + 2..]).process_group(0).spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("timeout: {cmd}: not found");
            exit(127)
        }
        Err(e) => {
            eprintln!("timeout: {cmd}: {e}");
            exit(126)
        }
    };
    let pid = child.id() as i32;
    let t0 = Instant::now();
    let mut timed_out = false;
    let mut kill_at: Option<Instant> = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {}
            Err(e) => {
                eprintln!("timeout: wait: {e}");
                exit(125)
            }
        }
        if !timed_out && t0.elapsed() >= limit {
            timed_out = true;
            // the whole group: COMMAND and whatever it started
            unsafe { libc::kill(-pid, sig) };
            kill_at = kill_after.map(|k| Instant::now() + k);
            if sig == libc::SIGKILL {
                let _ = child.kill();
            }
        }
        if let Some(t) = kill_at {
            if Instant::now() >= t {
                unsafe { libc::kill(-pid, libc::SIGKILL) };
                let _ = child.kill();
                kill_at = None;
            }
        }
        sleep(Duration::from_millis(20));
    };
    if timed_out {
        exit(124)
    }
    match (status.code(), status.signal()) {
        (Some(c), _) => exit(c),
        (None, Some(s)) => exit(128 + s),
        _ => exit(125),
    }
}
