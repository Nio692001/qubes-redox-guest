//! qubes-supervise: keep one Qubes agent running in a Redox qube.
//!
//! Redox's init starts a service once and only reaps it, so a crashed
//! qrexec-agent or qubesdb-agent stayed down until the qube restarted.
//! This wrapper runs the agent as its child and starts it again when it
//! exits, with a short back-off. A run shorter than 60 s counts as a failed
//! start, whatever its exit status; after 5 failed starts in a row it gives up
//! and leaves the agent down (fail closed; owner, 2026-11-25), so a crash loop
//! is found and fixed rather than hidden. (Until 2026-11-25 evening it counted
//! exits inside a 60 s window, which a slow loop with a growing back-off never
//! filled: seen with qubesdb-agent, event-channel notify fix.) Every exit is logged with
//! its status, so the root cause can be read afterwards in
//! /scheme/logging/xen/qubes-supervise/<name>.log.
//!
//! Usage: qubes-supervise <name> <program> [args...]

use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

/// Failed starts in a row (runs shorter than HEALTHY) before giving up.
const MAX_RESTARTS: u32 = 5;
/// A child that ran this long counts as healthy: the count and back-off start over.
const HEALTHY: Duration = Duration::from_secs(60);
const FIRST_DELAY: Duration = Duration::from_secs(1);
const MAX_DELAY: Duration = Duration::from_secs(30);

#[derive(Debug, PartialEq)]
enum Next {
    Restart(Duration),
    GiveUp,
}

/// What to do after a run of `ran`, given the failed starts so far (updated
/// in place) and the delay used last time.
fn after_exit(failed: &mut u32, ran: Duration, last: Duration) -> Next {
    if ran >= HEALTHY {
        *failed = 0;
        return Next::Restart(FIRST_DELAY);
    }
    *failed += 1;
    if *failed > MAX_RESTARTS {
        return Next::GiveUp;
    }
    if last.is_zero() {
        Next::Restart(FIRST_DELAY)
    } else {
        Next::Restart((last * 2).min(MAX_DELAY))
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(name), Some(prog)) = (args.next(), args.next()) else {
        eprintln!("usage: qubes-supervise <name> <program> [args...]");
        std::process::exit(2);
    };
    let rest: Vec<String> = args.collect();
    common::setup_logging(
        "xen",
        "qubes-supervise",
        &name,
        common::output_level(),
        common::file_level(),
    );
    let mut failed = 0u32;
    let mut delay = Duration::ZERO;
    let mut starts = 0u32;
    loop {
        starts += 1;
        let began = Instant::now();
        let status = match Command::new(&prog).args(&rest).spawn() {
            Ok(mut child) => {
                log::info!(
                    "{name}: started {prog} (start {starts}, pid {})",
                    child.id()
                );
                match child.wait() {
                    Ok(s) => format!("{s:?}"),
                    Err(e) => format!("wait failed: {e}"),
                }
            }
            Err(e) => format!("spawn failed: {e}"),
        };
        let ran = began.elapsed();
        log::warn!(
            "{name}: {prog} exited after {:.1} s: {status}",
            ran.as_secs_f64()
        );
        match after_exit(&mut failed, ran, delay) {
            Next::Restart(d) => {
                if ran >= HEALTHY {
                    delay = Duration::ZERO;
                }
                log::info!(
                    "{name}: restarting in {} s (failed starts in a row: {failed})",
                    d.as_secs()
                );
                delay = d;
                thread::sleep(d);
            }
            Next::GiveUp => {
                log::error!(
                    "{name}: {MAX_RESTARTS} restarts in a row each ran under {} s, giving up; {prog} stays down until the qube restarts",
                    HEALTHY.as_secs()
                );
                std::process::exit(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn first_exit_restarts_after_one_second() {
        let mut f = 0;
        assert_eq!(
            after_exit(&mut f, s(1), Duration::ZERO),
            Next::Restart(s(1))
        );
        assert_eq!(f, 1);
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let mut f = 0;
        assert_eq!(after_exit(&mut f, s(1), s(16)), Next::Restart(s(30)));
        let mut f = 0;
        assert_eq!(after_exit(&mut f, s(1), s(2)), Next::Restart(s(4)));
    }

    #[test]
    fn healthy_run_resets_count_and_backoff() {
        let mut f = 4;
        assert_eq!(after_exit(&mut f, s(61), s(16)), Next::Restart(s(1)));
        assert_eq!(f, 0);
    }

    #[test]
    fn gives_up_on_the_sixth_short_run_in_a_row() {
        let mut f = 0;
        let mut d = Duration::ZERO;
        for i in 0..5 {
            match after_exit(&mut f, s(1), d) {
                Next::Restart(x) => d = x,
                Next::GiveUp => panic!("gave up after {} runs", i + 1),
            }
        }
        assert_eq!(after_exit(&mut f, s(1), d), Next::GiveUp);
    }

    #[test]
    fn slow_loop_of_30_s_runs_still_gives_up() {
        // qubesdb-agent's fallback loop on 2026-11-25: each run 30 s, growing back-off.
        let mut f = 0;
        let mut d = Duration::ZERO;
        let mut n = 0;
        loop {
            n += 1;
            match after_exit(&mut f, s(30), d) {
                Next::Restart(x) => d = x,
                Next::GiveUp => break,
            }
            assert!(n < 10, "never gave up");
        }
        assert_eq!(n, 6);
    }
}
