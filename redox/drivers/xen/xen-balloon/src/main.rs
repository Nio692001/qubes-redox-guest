//! xen-balloon: the two guest halves of Qubes's memory balancing.
//!
//! - Balloon (Linux: drivers/xen/xen-balloon.c): dom0's qmemman writes the
//!   domain's memory target in KiB to xenstore memory/target. This daemon
//!   watches it and passes it, in pages, to the kernel (/scheme/kernel.xen/balloon),
//!   which gives free frames back to Xen or takes them again.
//! - meminfo-writer (Qubes: qubes-linux-utils/qmemman/meminfo-writer.c): reports
//!   the memory in use, in KiB, to memory/meminfo, so qmemman can size the
//!   target. Like Linux's, it checks on a timer (every 0.1 s) and writes
//!   only when the value moved by more than 30 MB.
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;

use syscall::data::TimeSpec;

const THRESHOLD_KB: i64 = 30_000;
/// How often memory use is checked: 0.1 s, as Qubes runs meminfo-writer on Linux.
const PERIOD_MS: u64 = 100;

fn xs_read(path: &str) -> Option<String> {
    let s = fs::read_to_string(format!("/scheme/xenbus/read/{path}")).ok()?;
    Some(s.trim_end_matches('\0').trim().to_string())
}

fn xs_write(path: &str, value: &str) -> std::io::Result<()> {
    OpenOptions::new()
        .write(true)
        .open(format!("/scheme/xenbus/write/{path}"))?
        .write_all(value.as_bytes())
}

/// (current domain pages, free pages) from the kernel.
fn state() -> Option<(i64, i64)> {
    let s = fs::read_to_string("/scheme/kernel.xen/balloon").ok()?;
    let mut it = s.split_whitespace();
    let mut cur = None;
    let mut free = None;
    while let (Some(k), Some(v)) = (it.next(), it.next()) {
        match k {
            "current" => cur = v.parse().ok(),
            "free" => free = v.parse().ok(),
            _ => {}
        }
    }
    Some((cur?, free?))
}

/// Fire the timer  milliseconds from now.
fn arm(timer: &mut File, ms: u64) {
    let mut t = TimeSpec::default();
    if timer.read(&mut t).is_ok() {
        let ns = t.tv_nsec as u64 + (ms % 1000) * 1_000_000;
        t.tv_sec += (ms / 1000) as i64 + (ns / 1_000_000_000) as i64;
        t.tv_nsec = (ns % 1_000_000_000) as i32;
        let _ = timer.write(&t);
    }
}

fn main() {
    common::setup_logging(
        "xen",
        "xen-balloon",
        "xen-balloon",
        common::output_level(),
        common::file_level(),
    );
    let Some((cur, _)) = state() else {
        log::warn!("xen-balloon: no /scheme/kernel.xen/balloon; not a Xen guest?");
        return;
    };
    let mut watch = match OpenOptions::new()
        .read(true)
        .open("/scheme/xenbus/watch/memory/target")
    {
        Ok(w) => w,
        Err(e) => {
            log::warn!("xen-balloon: no watch on memory/target: {e}");
            return;
        }
    };
    let mut timer = OpenOptions::new()
        .read(true)
        .write(true)
        .open(format!("/scheme/time/{}", syscall::flag::CLOCK_MONOTONIC))
        .expect("xen-balloon: timer");
    let mut queue = event::EventQueue::new().expect("xen-balloon: event queue");
    event::user_data! {
        enum Ev {
            Target,
            Timer,
        }
    };
    queue
        .subscribe(
            watch.as_raw_fd() as usize,
            Ev::Target,
            event::EventFlags::READ,
        )
        .expect("xen-balloon: subscribe");
    queue
        .subscribe(
            timer.as_raw_fd() as usize,
            Ev::Timer,
            event::EventFlags::READ,
        )
        .expect("xen-balloon: subscribe");
    let _ = xs_write("memory/swapinfo", "0");
    log::info!(
        "xen-balloon: {} MiB at start; following memory/target, reporting memory/meminfo",
        cur * 4 / 1024
    );

    let mut seen = 0u64;
    let mut last_target = None;
    let mut prev_used: i64 = 0;
    arm(&mut timer, PERIOD_MS);
    loop {
        // memory/target changed (or the first, immediate watch event)
        let mut b = [0u8; 8];
        let count = match watch.read(&mut b) {
            Ok(8) => u64::from_ne_bytes(b),
            _ => seen,
        };
        if count != seen {
            seen = count;
            if let Some(kib) = xs_read("memory/target").and_then(|v| v.parse::<u64>().ok()) {
                if last_target != Some(kib) {
                    last_target = Some(kib);
                    let r = OpenOptions::new()
                        .write(true)
                        .open("/scheme/kernel.xen/balloon")
                        .and_then(|mut f| f.write_all((kib / 4).to_string().as_bytes()));
                    if let Err(e) = r {
                        log::warn!("xen-balloon: setting target {kib} KiB: {e}");
                    }
                }
            }
        }
        // meminfo, checked on every wake (the timer fires once a second)
        if let Some((cur, free)) = state() {
            let used = (cur - free) * 4;
            if prev_used == 0 || (used - prev_used).abs() > THRESHOLD_KB {
                prev_used = used;
                let _ = xs_write("memory/meminfo", &used.to_string());
            }
        }
        match queue.next() {
            Some(Ok(ev)) => {
                if let Ev::Timer = ev.user_data {
                    arm(&mut timer, PERIOD_MS);
                }
            }
            _ => return,
        }
    }
}
