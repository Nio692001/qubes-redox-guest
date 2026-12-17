//! xenbusd: the one xenstore connection of this Xen guest, shared with other
//! drivers through the `xenbus` scheme (see scheme.rs).
//!
//! Connects through the xenstore ring (mapped with the memory scheme) and its
//! event channel (from /scheme/kernel.xen), checks the connection by reading
//! this domain's name, then serves requests. One event queue waits on both the
//! scheme socket and the xenstore event channel, so watch events reach their
//! handles (and their readers' event queues) without anyone polling.
mod scheme;
mod xs;

use std::fs;

use common::{physmap, MemoryType, Prot};
use redox_scheme::{Response, SignalBehavior, Socket};
use scheme_utils::ReadinessBased;
use syscall::EventFlags;

fn param(name: &str) -> Option<u64> {
    fs::read_to_string(format!("/scheme/kernel.xen/param/{name}"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Ask QEMU's Xen platform device to remove the emulated IDE disks and network
/// cards (xen docs/misc/hvm-emulated-unplug): read the magic 0x49d2 from I/O port
/// 0x10, then write the unplug mask there. Must run before any disk or network
/// driver touches the emulated devices; in the initfs, before pcid-spawner.
fn unplug() {
    use common::io::{Io, Pio};
    if let Err(e) = common::acquire_port_io_rights() {
        log::warn!("xenbusd: unplug: no I/O port rights: {e}");
        return;
    }
    let mut port = Pio::<u16>::new(0x10);
    let magic = port.read();
    if magic != 0x49d2 {
        log::warn!("xenbusd: unplug: no Xen platform device (port 0x10 reads {magic:#06x})");
        return;
    }
    // 1 = all IDE disks, 2 = all network cards.
    port.write(1 | 2);
    log::info!("xenbusd: unplugged the emulated IDE disks and network cards");
}

fn main() {
    if std::env::args().any(|a| a == "--unplug") {
        unplug();
    }
    daemon::SchemeDaemon::new(daemon);
}

fn daemon(daemon: daemon::SchemeDaemon) -> ! {
    common::setup_logging(
        "xen",
        "xenbusd",
        "xenbusd",
        common::output_level(),
        common::file_level(),
    );
    common::init();
    let (Some(pfn), Some(port)) = (param("xenstore-pfn"), param("xenstore-evtchn")) else {
        log::error!("xenbusd: not a Xen guest, or no xenstore offered");
        std::process::exit(1);
    };
    let page = unsafe {
        physmap(
            pfn as usize * 4096,
            4096,
            Prot {
                read: true,
                write: true,
            },
            MemoryType::Writeback,
        )
    }
    .expect("xenbusd: mapping the xenstore ring failed") as *mut u8;
    let mut xs = xs::Xenstore::new(page, port as u32)
        .expect("xenbusd: binding the xenstore event channel failed");
    let name = xs.read("name").unwrap_or_else(|e| format!("<{e:?}>"));
    let domid = xs.read("domid").unwrap_or_else(|e| format!("<{e:?}>"));
    log::info!("xenbusd: connected to xenstore (pfn {pfn:#x}, event channel {port}) as {name:?}, domid {domid}");

    let socket = Socket::nonblock().expect("xenbusd: failed to create the xenbus scheme");
    let mut scheme = scheme::XenbusScheme::new(xs);
    let socket_fd = socket.inner().raw();
    let evtchn_fd = scheme.evtchn_fd();
    let mut handler = ReadinessBased::new(Box::new(socket), 16);
    let event_queue = event::EventQueue::new().expect("xenbusd: failed to create an event queue");
    event::user_data! {
        enum Ev {
            Scheme,
            Xen,
        }
    };
    event_queue
        .subscribe(socket_fd, Ev::Scheme, event::EventFlags::READ)
        .expect("xenbusd: event queue (socket)");
    event_queue
        .subscribe(evtchn_fd, Ev::Xen, event::EventFlags::READ)
        .expect("xenbusd: event queue (event channel)");
    let _ = daemon.ready_sync_scheme(handler.socket(), &mut scheme);
    libredox::call::setrens(0, 0).expect("xenbusd: failed to enter the null namespace");
    for ev in event_queue {
        let _ = ev.expect("xenbusd: event queue");
        handler
            .read_and_process_requests(&mut scheme)
            .expect("xenbusd: reading requests");
        handler
            .poll_all_requests(&mut scheme)
            .expect("xenbusd: polling requests");
        handler
            .write_responses()
            .expect("xenbusd: writing responses");
        for id in scheme.take_changed() {
            let _ = handler.socket().write_response(
                Response::post_fevent(id, EventFlags::EVENT_READ.bits()),
                SignalBehavior::Restart,
            );
        }
    }
    unreachable!()
}
