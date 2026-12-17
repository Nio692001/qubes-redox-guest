//! xen-control: what Linux's drivers/xen/manage.c does for shutdown. The
//! toolstack (libxl, under Qubes's qvm-shutdown) writes "poweroff" or "reboot"
//! to this domain's xenstore node control/shutdown; this daemon watches the node
//! and then stops the system the way Redox's own `shutdown` command does
//! (/scheme/sys/kstop), whose kernel side asks Xen to end the domain.
//!
//! It acknowledges each request by clearing the node (libxl waits for that:
//! without it libvirt blocks for 60 s and qvm-shutdown fails), advertises
//! control/feature-poweroff and feature-reboot, as Linux does, and
//! sleeps on the watch through an event queue: no polling.
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;

fn xs_read(path: &str) -> Option<String> {
    let s = fs::read_to_string(format!("/scheme/xenbus/read/{path}")).ok()?;
    Some(s.trim_end_matches('\0').trim().to_string())
}

fn xs_write(path: &str, value: &str) -> std::io::Result<()> {
    fs::write(format!("/scheme/xenbus/write/{path}"), value)
}

fn main() {
    common::setup_logging(
        "xen",
        "xen-control",
        "xen-control",
        common::output_level(),
        common::file_level(),
    );
    for f in ["feature-poweroff", "feature-reboot"] {
        if let Err(e) = xs_write(&format!("control/{f}"), "1") {
            log::warn!("xen-control: could not write control/{f}: {e}");
        }
    }
    let mut watch = match OpenOptions::new()
        .read(true)
        .open("/scheme/xenbus/watch/control/shutdown")
    {
        Ok(w) => w,
        Err(e) => {
            log::warn!("xen-control: no watch on control/shutdown ({e}); not a Xen guest?");
            return;
        }
    };
    let mut queue = event::EventQueue::new().expect("xen-control: event queue");
    event::user_data! {
        enum Ev {
            Watch,
        }
    };
    queue
        .subscribe(
            watch.as_raw_fd() as usize,
            Ev::Watch,
            event::EventFlags::READ,
        )
        .expect("xen-control: event queue subscribe");
    log::info!("xen-control: waiting for shutdown requests on control/shutdown");

    let mut seen = 0u64;
    loop {
        let mut b = [0u8; 8];
        let count = match watch.read(&mut b) {
            Ok(8) => u64::from_ne_bytes(b),
            _ => seen,
        };
        if count != seen {
            seen = count;
            let req = xs_read("control/shutdown").unwrap_or_default();
            if !req.is_empty() {
                // Acknowledge first, as Linux does: libxl (and so libvirt and
                // qvm-shutdown) waits up to 60 s for the node to be cleared.
                if let Err(e) = fs::File::open("/scheme/xenbus/clear/control/shutdown") {
                    log::warn!("xen-control: could not acknowledge: {e}");
                }
            }
            let action = match req.as_str() {
                "poweroff" | "halt" => Some("shutdown"),
                "reboot" => Some("reset"),
                "" => None,
                other => {
                    log::warn!("xen-control: ignoring control/shutdown = {other:?}");
                    None
                }
            };
            if let Some(a) = action {
                log::info!("xen-control: toolstack asked for {req}: stopping the system");
                if let Err(e) = fs::write("/scheme/sys/kstop", a) {
                    log::error!("xen-control: /scheme/sys/kstop: {e}");
                }
            }
        }
        match queue.next() {
            Some(Ok(_)) => {}
            _ => {
                log::error!("xen-control: event queue ended");
                return;
            }
        }
    }
}
