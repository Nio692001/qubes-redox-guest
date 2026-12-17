//! fxfork [fork|nofork] [rounds]: does a mutex unlock reach a waiter when the process forked
//! in between? Test program for hardening (the lost wakeup); test images only.
//!
//! Each round: main holds a Mutex, a second thread blocks on it, main forks a child that only
//! sleeps (so the parent's pages stay CoW-shared), then main unlocks. PASS when the waiter gets
//! the lock within 1 s in every round. `nofork` is the control: the same without the fork.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "fork".into());
    let rounds: u32 = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(20);
    let mut lost = 0;
    for r in 0..rounds {
        let m = Arc::new(Mutex::new(0u32));
        let got = Arc::new(AtomicBool::new(false));
        let g = m.lock().unwrap();
        let (m2, got2) = (m.clone(), got.clone());
        let t = thread::spawn(move || {
            let _g = m2.lock().unwrap();
            got2.store(true, Ordering::SeqCst);
        });
        thread::sleep(Duration::from_millis(100));
        let pid = if mode == "fork" {
            let p = unsafe { libc::fork() };
            if p == 0 {
                unsafe {
                    libc::usleep(1_500_000);
                    libc::_exit(0);
                }
            }
            p
        } else {
            0
        };
        drop(g);
        let mut ok = false;
        for _ in 0..100 {
            if got.load(Ordering::SeqCst) {
                ok = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        if pid > 0 {
            let mut st = 0;
            unsafe { libc::waitpid(pid, &mut st, 0) };
        }
        if ok {
            let _ = t.join();
        } else {
            lost += 1;
            let free = m.try_lock().is_ok();
            println!("round {r}: LOST waiter still asleep 1 s after unlock; lock free={free}");
        }
    }
    println!(
        "fxfork mode={mode} rounds={rounds} lost={lost} {}",
        if lost == 0 { "PASS" } else { "FAIL" }
    );
}
