//! qubes-sync-time for Redox: set this qube's clock from dom0, as a Linux qube's
//! qubes-sync-time does. At boot Redox already takes its realtime from Xen's wall clock;
//! this keeps it in step afterwards (and corrects a boot where Xen's clock was off).
//!
//! It asks `qubes.GetDate+nanoseconds` through qrexec (the stock policy answers it from
//! dom0, which takes the time from the clock qube) and sets the kernel's start time
//! (`/scheme/sys/update_time_offset`: realtime = start + monotonic). One sync at start,
//! then one every `INTERVAL`. `--once` syncs once and exits (for tests and by hand).
//! Runs as root (the sys scheme is root's). The reply comes from dom0, but is still
//! parsed strictly, by Linux's qvm-sync-clock rules: at most 36 bytes
//! read, ASCII, exactly 36 (`YYYY-MM-DDTHH:MM:SS,nnnnnnnnn+00:00\n`) or 26
//! (`YYYY-MM-DDTHH:MM:SS+00:00\n`) bytes, UTC only, a sane year; on any failure the clock is
//! left as it was. A qube that is itself the clock qube (`clocksync` service on) does not sync.
//! Test hooks (root): `--check` parses a reply from stdin and prints the verdict without
//! setting anything; `--skew SECS` moves this qube's clock by SECS (to show a correction).
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

const NANOS: i128 = 1_000_000_000;
/// Linux's qubes-sync-time timer runs every 6 hours (CLAIMED from memory of the unit).
const INTERVAL: Duration = Duration::from_secs(6 * 3600);
/// Linux's qvm-sync-clock reads at most this many bytes of the reply.
const MAX_REPLY: usize = 36;
/// The qubesdb service switch a clock qube carries (qubesdb-agent writes it here).
const CLOCKSYNC: &str = "/var/run/qubes-service/clocksync";

/// Days from 1970-01-01 to `y-m-d` (proleptic Gregorian; Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// `qubes.GetDate+nanoseconds`'s answer, `2026-11-25T04:04:55,393122940+00:00`, as
/// nanoseconds since the epoch. Also takes the plain `qubes.GetDate` form (no `,nnnnnnnnn`).
/// Only UTC (`+00:00`) is accepted: dom0 answers in UTC.
fn parse_getdate(s: &str) -> Result<i128, String> {
    if !s.is_ascii() || !(s.len() == 36 || s.len() == 26) || !s.ends_with('\n') {
        return Err(format!(
            "unexpected reply ({} bytes; wanted 36 or 26 ASCII bytes ending in a newline)",
            s.len()
        ));
    }
    let s = &s[..s.len() - 1];
    let bad = || {
        format!(
            "unexpected date {:?}",
            s.chars().take(40).collect::<String>()
        )
    };
    let core = s.strip_suffix("+00:00").ok_or_else(bad)?;
    let (main, frac) = match core.split_once(',') {
        Some((m, f)) => (m, Some(f)),
        None => (core, None),
    };
    let b = main.as_bytes();
    if b.len() != 19
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return Err(bad());
    }
    let num = |r: std::ops::Range<usize>| -> Result<i64, String> {
        let t = &main[r];
        if t.bytes().all(|c| c.is_ascii_digit()) {
            t.parse().map_err(|_| bad())
        } else {
            Err(bad())
        }
    };
    let (y, mo, d, h, mi, se) = (
        num(0..4)?,
        num(5..7)?,
        num(8..10)?,
        num(11..13)?,
        num(14..16)?,
        num(17..19)?,
    );
    if !(2024..=2100).contains(&y)
        || !(1..=12).contains(&mo)
        || !(1..=31).contains(&d)
        || h > 23
        || mi > 59
        || se > 60
    {
        return Err(bad());
    }
    let ns = match frac {
        None => 0,
        Some(f) if f.len() == 9 && f.bytes().all(|c| c.is_ascii_digit()) => {
            f.parse::<i128>().map_err(|_| bad())?
        }
        Some(_) => return Err(bad()),
    };
    let secs = days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se;
    Ok(secs as i128 * NANOS + ns)
}

/// The kernel's new start time for `target` (realtime wanted, ns) at `monotonic` (ns).
fn new_start(target: i128, monotonic: i128) -> Result<u128, String> {
    let s = target - monotonic;
    if s < 0 {
        Err(format!(
            "monotonic {monotonic} ns is past the date dom0 gave"
        ))
    } else {
        Ok(s as u128)
    }
}

fn clock(id: libc::clockid_t) -> i128 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(id, &mut t) };
    t.tv_sec as i128 * NANOS + t.tv_nsec as i128
}

/// Reads at most `MAX_REPLY` + 1 bytes, so an over-long reply is seen and refused.
fn read_reply(r: &mut dyn Read) -> Result<String, String> {
    let mut buf = Vec::new();
    r.take(MAX_REPLY as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("reading the reply: {e}"))?;
    if buf.len() > MAX_REPLY {
        return Err(format!("reply longer than {MAX_REPLY} bytes"));
    }
    String::from_utf8(buf).map_err(|_| "reply not UTF-8".to_string())
}

fn set_realtime(target: i128) -> Result<(), String> {
    let start = new_start(target, clock(libc::CLOCK_MONOTONIC))?;
    OpenOptions::new()
        .write(true)
        .open("/scheme/sys/update_time_offset")
        .and_then(|mut f| f.write_all(&start.to_ne_bytes()))
        .map_err(|e| format!("setting the clock: {e}"))
}

/// longest wait for qubes.GetDate's reply.
const REPLY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

fn sync() -> Result<i128, String> {
    let mut child = Command::new("/usr/bin/qrexec-client-vm")
        .args(["@default", "qubes.GetDate+nanoseconds"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("qrexec-client-vm: {e}"))?;
    // a clock VM that sends part of a reply and keeps the stream open must not
    // block the sync loop for good: kill qrexec-client-vm after REPLY_TIMEOUT.
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watch = {
        let done = done.clone();
        let pid = child.id() as libc::pid_t;
        std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            while t0.elapsed() < REPLY_TIMEOUT {
                if done.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            if !done.load(std::sync::atomic::Ordering::SeqCst) {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        })
    };
    let text = read_reply(child.stdout.as_mut().expect("piped stdout"));
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = watch.join();
    let _ = child.kill();
    let status = child.wait().map_err(|e| format!("qrexec-client-vm: {e}"))?;
    let text = text?;
    if !status.success() && text.is_empty() {
        return Err(format!("qubes.GetDate refused or failed ({status})"));
    }
    let target = parse_getdate(&text)?;
    let before = clock(libc::CLOCK_REALTIME);
    set_realtime(target)?;
    Ok(target - before)
}

fn main() {
    common::setup_logging(
        "xen",
        "qubes-sync-time",
        "qubes-sync-time",
        common::output_level(),
        common::file_level(),
    );
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--check") {
        let r = read_reply(&mut std::io::stdin()).and_then(|t| parse_getdate(&t));
        match r {
            Ok(ns) => {
                println!("ACCEPTED {ns}");
                std::process::exit(0)
            }
            Err(e) => {
                println!("REFUSED {e}");
                std::process::exit(1)
            }
        }
    }
    if let Some(i) = args.iter().position(|a| a == "--skew") {
        let secs: i128 = args
            .get(i + 1)
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| {
                eprintln!("qubes-sync-time: --skew needs whole seconds");
                std::process::exit(2)
            });
        match set_realtime(clock(libc::CLOCK_REALTIME) + secs * NANOS) {
            Ok(()) => {
                log::warn!("qubes-sync-time: clock moved by {secs} s on request (--skew)");
                std::process::exit(0)
            }
            Err(e) => {
                eprintln!("qubes-sync-time: {e}");
                std::process::exit(1)
            }
        }
    }
    if std::path::Path::new(CLOCKSYNC).exists() {
        log::info!("qubes-sync-time: this qube is the clock qube (clocksync on); not syncing");
        std::process::exit(0);
    }
    let once = args.iter().any(|a| a == "--once");
    let mut first = true;
    loop {
        // At boot the agent may not answer yet: a few tries, 3 s apart.
        let tries = if first { 10 } else { 1 };
        let mut last = String::new();
        let mut done = false;
        for i in 0..tries {
            match sync() {
                Ok(d) => {
                    log::info!(
                        "qubes-sync-time: clock set from dom0 (moved {:+.3} s)",
                        d as f64 / 1e9
                    );
                    done = true;
                    break;
                }
                Err(e) => last = e,
            }
            if i + 1 < tries {
                thread::sleep(Duration::from_secs(3));
            }
        }
        if !done {
            log::error!("qubes-sync-time: {last}");
        }
        if once {
            std::process::exit(if done { 0 } else { 1 });
        }
        first = false;
        thread::sleep(INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both_getdate_forms() {
        // 2026-11-25T04:04:55Z = 1795579495 (date -u +%s in test-qube at that second)
        assert_eq!(
            parse_getdate("2026-11-25T04:04:55+00:00\n"),
            Ok(1795579495 * NANOS)
        );
        assert_eq!(
            parse_getdate("2026-11-25T04:04:55,393122940+00:00\n"),
            Ok(1795579495 * NANOS + 393122940)
        );
        assert_eq!(
            parse_getdate("2024-02-29T00:00:00+00:00\n"),
            Ok(1709164800 * NANOS)
        );
    }

    #[test]
    fn refuses_other_formats_zones_and_years() {
        for s in [
            "",
            "garbage",
            "2026-11-25T04:04:55",
            "2026-11-25T04:04:55+01:00",
            "2026-11-25 04:04:55+00:00",
            "2026-11-25T04:04:55,39+00:00",
            "2026-11-25T04:04:5x+00:00",
            "1970-01-01T00:00:00+00:00",
            "9999-01-01T00:00:00+00:00",
            "2026-13-01T00:00:00+00:00",
            "2026-11-25T24:00:00+00:00",
            "+026-11-25T04:04:55+00:00",
            "2026-11-25T04:04:55,-93122940+00:00",
            "2026-11-25T04:04:55+00:00",
            "2026-11-25T04:04:55+00:00\n\n",
            "2026-11-25T04:04:55+00:00\r\n",
            "2021-01-01T00:00:00+00:00\n",
            "2026-11-25T04:04:55+01:00\n",
            "2026-11-25T04:04:55,393122940+01:00\n",
        ] {
            assert!(parse_getdate(s).is_err(), "{s:?}");
        }
    }

    #[test]
    fn reply_cap_is_36_bytes() {
        let ok = "2026-11-25T04:04:55,393122940+00:00\n";
        assert_eq!(read_reply(&mut ok.as_bytes()).as_deref(), Ok(ok));
        let long = "2026-11-25T04:04:55,3931229400+00:00\n";
        assert!(read_reply(&mut long.as_bytes()).is_err());
    }

    #[test]
    fn new_start_is_target_minus_monotonic_and_never_negative() {
        assert_eq!(
            new_start(1795579495 * NANOS, 30 * NANOS),
            Ok((1795579465 * NANOS) as u128)
        );
        assert!(new_start(5, 6).is_err());
    }
}
