//! xen-netfrontd: Xen's paravirtual network card (netfront) for Redox, stage 2e.
//!
//! For device/vif/0 in xenstore (through the xenbus scheme):
//! 1. share a TX and an RX ring page with the backend (grants) and make one event channel,
//! 2. grant a fixed pool of TX and RX buffer pages, post the RX pages,
//! 3. publish ring refs, event channel and features, go to state 4 (Connected),
//! 4. wait for the backend to reach 4, then serve `network.xen-vif-0` through driver-network,
//! 5. follow the backend: when the net qube goes away (backend state 5, 6 or gone) the link
//!    goes down and packets are dropped; when a fresh device appears (frontend state 1) the
//!    rings are made again for the new backend. The card the network stack sees stays.
//!
//! Packets are copied in and out of the granted pages (rx-copy mode, no
//! checksum offload, no scatter-gather, no GSO): simple and slow on purpose.
//! Waits never sleep, they yield: short sleeps were seen never to wake (2d).
mod ring;

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use driver_network::{NetworkAdapter, NetworkScheme};

use crate::ring::NetFront;

fn xs_read(path: &str) -> Option<String> {
    fs::read_to_string(format!("/scheme/xenbus/read/{path}"))
        .ok()
        .map(|s| s.trim_end_matches('\0').to_string())
}

fn xs_write(path: &str, value: &str) -> std::io::Result<()> {
    OpenOptions::new()
        .write(true)
        .open(format!("/scheme/xenbus/write/{path}"))?
        .write_all(value.as_bytes())
}

fn xs_list(path: &str) -> Vec<String> {
    fs::read_to_string(format!("/scheme/xenbus/list/{path}"))
        .map(|s| {
            s.lines()
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Wait for a xenstore value to satisfy `ok`, up to `secs` (yielding between reads).
fn wait_for(path: &str, secs: u64, ok: impl Fn(&str) -> bool) -> Option<String> {
    let start = Instant::now();
    loop {
        if let Some(v) = xs_read(path) {
            if ok(&v) {
                return Some(v);
            }
        }
        if start.elapsed() > Duration::from_secs(secs) {
            return xs_read(path);
        }
        std::thread::yield_now();
    }
}

fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let v: Vec<u8> = s
        .split(':')
        .filter_map(|p| u8::from_str_radix(p, 16).ok())
        .collect();
    v.try_into().ok()
}

/// The card the network stack sees. It outlives its backend: with no backend, nothing
/// arrives and what is sent is dropped, as on a card with its cable pulled.
struct Link {
    mac: [u8; 6],
    nf: Option<NetFront>,
}

impl NetworkAdapter for Link {
    fn mac_address(&mut self) -> [u8; 6] {
        self.mac
    }

    fn available_for_read(&mut self) -> usize {
        self.nf.as_mut().map_or(0, |n| n.available_for_read())
    }

    fn read_packet(&mut self, buf: &mut [u8]) -> syscall::error::Result<Option<usize>> {
        match &mut self.nf {
            Some(n) => n.read_packet(buf),
            None => Ok(None),
        }
    }

    fn write_packet(&mut self, buf: &[u8]) -> syscall::error::Result<usize> {
        match &mut self.nf {
            Some(n) => n.write_packet(buf),
            None => Ok(buf.len()),
        }
    }
}

fn watch(path: &str) -> Option<fs::File> {
    OpenOptions::new()
        .read(true)
        .open(format!("/scheme/xenbus/watch/{path}"))
        .map_err(|e| log::warn!("xen-netfrontd: no watch on {path}: {e}"))
        .ok()
}

fn drain(w: &mut fs::File) {
    let mut b = [0u8; 8];
    let _ = w.read(&mut b);
}

/// What the backend's state means for the link.
fn backend_gone(state: Option<&str>) -> bool {
    matches!(state, None | Some("5") | Some("6"))
}

fn connect(id: &str) -> Result<(NetFront, String, [u8; 6]), String> {
    let fe = format!("device/vif/{id}");
    let be = xs_read(&format!("{fe}/backend")).ok_or("no backend path")?;
    let be_id: u16 = xs_read(&format!("{fe}/backend-id"))
        .and_then(|v| v.parse().ok())
        .ok_or("no backend-id")?;
    let mac_s = xs_read(&format!("{fe}/mac")).ok_or("no mac")?;
    let mac = parse_mac(&mac_s).ok_or(format!("bad mac {mac_s:?}"))?;
    log::info!("xen-netfrontd: vif {id}: backend {be} in d{be_id}, mac {mac_s}");

    let bstate = wait_for(&format!("{be}/state"), 10, |v| v == "2").unwrap_or_default();
    if bstate != "2" {
        return Err(format!("backend state {bstate:?}, wanted 2 (InitWait)"));
    }

    let nf = NetFront::new(be_id, mac).map_err(|e| format!("ring setup: {e}"))?;
    let w = |k: &str, v: String| {
        xs_write(&format!("{fe}/{k}"), &v).map_err(|e| format!("write {k}: {e}"))
    };
    w("tx-ring-ref", nf.tx_ref.to_string())?;
    w("rx-ring-ref", nf.rx_ref.to_string())?;
    w("event-channel", nf.port.to_string())?;
    w("request-rx-copy", "1".into())?;
    w("feature-rx-notify", "1".into())?;
    w("feature-sg", "0".into())?;
    w("feature-gso-tcpv4", "0".into())?;
    w("feature-gso-tcpv6", "0".into())?;
    w("feature-no-csum-offload", "1".into())?;
    w("feature-ipv6-csum-offload", "0".into())?;
    w("state", "4".into())?;
    log::info!(
        "xen-netfrontd: vif {id}: tx-ring-ref {}, rx-ring-ref {}, event channel {}, state 4",
        nf.tx_ref,
        nf.rx_ref,
        nf.port
    );

    let bstate = wait_for(&format!("{be}/state"), 10, |v| v == "4").unwrap_or_default();
    if bstate != "4" {
        return Err(format!("backend state {bstate:?}, wanted 4 (Connected)"));
    }
    log::info!("xen-netfrontd: vif {id}: connected");
    Ok((nf, be, mac))
}

fn main() {
    daemon::Daemon::new(daemon);
}

fn daemon(daemon: daemon::Daemon) -> ! {
    common::setup_logging(
        "xen",
        "xen-netfrontd",
        "xen-netfrontd",
        common::output_level(),
        common::file_level(),
    );
    common::init();
    // No card at boot (a qube started with no net qube): tell init we're up and wait for one,
    // as Linux's netfront waits for a hotplugged vif. The network stack picks it up.
    let mut daemon = Some(daemon);
    let id = match xs_list("device/vif").first().cloned() {
        Some(id) => id,
        None => {
            log::info!("xen-netfrontd: no PV network card yet: waiting for one");
            if let Some(d) = daemon.take() {
                d.ready();
            }
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                if let Some(id) = xs_list("device/vif").first().cloned() {
                    let fe = format!("device/vif/{id}");
                    if xs_read(&format!("{fe}/backend")).is_some() {
                        log::info!("xen-netfrontd: vif {id} attached after boot");
                        break id;
                    }
                }
            }
        }
    };
    let (nf, mut be, mac) = {
        let mut tries = 0;
        loop {
            match connect(&id) {
                Ok(c) => break c,
                // A card attached after boot may not have reached InitWait yet.
                Err(e) if daemon.is_none() && tries < 30 => {
                    tries += 1;
                    log::info!("xen-netfrontd: vif {id}: not ready yet ({e}), retrying");
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
                Err(e) => {
                    log::error!("xen-netfrontd: vif {id}: {e}");
                    std::process::exit(1);
                }
            }
        }
    };
    let mut evtchn_fd = nf.evtchn.as_raw_fd() as usize;
    let scheme_name = format!("network.xen-vif-{id}");
    let adapter = move || Link { mac, nf: Some(nf) };
    let mut scheme = match daemon {
        Some(d) => NetworkScheme::new(adapter, d, scheme_name.clone()),
        None => NetworkScheme::new_unmanaged(adapter, scheme_name.clone()),
    };
    log::info!("xen-netfrontd: serving {scheme_name}");

    let event_queue = event::EventQueue::new().unwrap();
    event::user_data! {
        enum Event {
            Scheme,
            Xen,
            Backend,
            Device,
        }
    };
    event_queue
        .subscribe(
            scheme.event_handle().raw(),
            Event::Scheme,
            event::EventFlags::READ,
        )
        .unwrap();
    event_queue
        .subscribe(evtchn_fd, Event::Xen, event::EventFlags::READ)
        .unwrap();
    let mut be_watch = watch(&format!("{be}/state"));
    if let Some(w) = &be_watch {
        let _ = event_queue.subscribe(
            w.as_raw_fd() as usize,
            Event::Backend,
            event::EventFlags::READ,
        );
    }
    let mut dev_watch = watch("device/vif");
    if let Some(w) = &dev_watch {
        let _ = event_queue.subscribe(
            w.as_raw_fd() as usize,
            Event::Device,
            event::EventFlags::READ,
        );
    }
    let fe = format!("device/vif/{id}");

    if let Some(n) = scheme.adapter_mut().nf.as_mut() {
        n.poll();
    }
    scheme.tick().unwrap();
    loop {
        let follow = match event_queue.next_event().unwrap().user_data {
            Event::Scheme => false,
            Event::Xen => {
                if let Some(n) = scheme.adapter_mut().nf.as_mut() {
                    n.poll();
                }
                false
            }
            Event::Backend => {
                if let Some(w) = &mut be_watch {
                    drain(w);
                }
                true
            }
            Event::Device => {
                if let Some(w) = &mut dev_watch {
                    drain(w);
                }
                true
            }
        };
        if follow && scheme.adapter().nf.is_some() {
            let st = xs_read(&format!("{be}/state"));
            if backend_gone(st.as_deref()) {
                let _ = event_queue.unsubscribe(evtchn_fd);
                if let Some(w) = be_watch.take() {
                    let _ = event_queue.unsubscribe(w.as_raw_fd() as usize);
                }
                // Rings, buffers and the event channel go with it (the kernel keeps a page
                // the backend still maps until it lets go).
                scheme.adapter_mut().nf = None;
                if xs_read(&format!("{fe}/state")).is_some() {
                    let _ = xs_write(&format!("{fe}/state"), "6");
                }
                log::warn!(
                    "xen-netfrontd: vif {id}: the net qube went away (backend state {}): link down, packets are dropped until one is attached",
                    st.as_deref().unwrap_or("gone")
                );
            }
        }
        if follow
            && scheme.adapter().nf.is_none()
            && xs_read(&format!("{fe}/state")).as_deref() == Some("1")
            && xs_read(&format!("{fe}/backend")).is_some()
        {
            match connect(&id) {
                Ok((mut nf, nbe, nmac)) => {
                    if nmac != mac {
                        log::warn!("xen-netfrontd: vif {id}: the new device has another MAC address; the network stack keeps the first one");
                    }
                    evtchn_fd = nf.evtchn.as_raw_fd() as usize;
                    let _ = event_queue.subscribe(evtchn_fd, Event::Xen, event::EventFlags::READ);
                    be = nbe;
                    be_watch = watch(&format!("{be}/state"));
                    if let Some(w) = &be_watch {
                        let _ = event_queue.subscribe(
                            w.as_raw_fd() as usize,
                            Event::Backend,
                            event::EventFlags::READ,
                        );
                    }
                    nf.poll();
                    scheme.adapter_mut().nf = Some(nf);
                    log::info!("xen-netfrontd: vif {id}: link up again (backend {be})");
                }
                Err(e) => log::warn!(
                    "xen-netfrontd: vif {id}: a new device appeared but was not connected: {e}"
                ),
            }
        }
        scheme.tick().unwrap();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn backend_states() {
        for gone in [None, Some("5"), Some("6")] {
            assert!(super::backend_gone(gone), "{gone:?}");
        }
        for here in [Some("1"), Some("2"), Some("3"), Some("4"), Some("")] {
            assert!(!super::backend_gone(here), "{here:?}");
        }
    }
}
