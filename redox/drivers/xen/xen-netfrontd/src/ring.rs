//! The netif TX and RX rings (xen/include/public/io/netif.h, ring.h), x86_64 layout.
//!
//! Each ring page: req_prod, req_event, rsp_prod, rsp_event (u32 each), 48 bytes
//! padding, then 256 entries.
//! - TX entry 12 bytes. Request: gref u32 @0, offset u16 @4, flags u16 @6, id u16 @8,
//!   size u16 @10. Response: id u16 @0, status i16 @2.
//! - RX entry 8 bytes. Request: id u16 @0, gref u32 @4. Response: id u16 @0,
//!   offset u16 @2, flags u16 @4, status i16 @6 (bytes received, or an error).
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::sync::atomic::{fence, Ordering};

use common::dma::Dma;
use driver_network::NetworkAdapter;
use syscall::error::{Error, Result, EIO};

const RING_ENTRIES: u32 = 256;
const RING_START: usize = 64;
const TX_ENTRY: usize = 12;
const RX_ENTRY: usize = 8;
/// Buffer pages in each pool. Well under the ring size, so the rings never fill.
const TX_BUFS: usize = 32;
const RX_BUFS: usize = 64;

/// Received packets kept for the network stack, and the size of one packet put together
/// from parts; beyond them packets are dropped, as a network card does.
const MAX_QUEUE: usize = 256;
const MAX_PACKET: usize = 65536;

const NETRXF_MORE_DATA: u16 = 1 << 2;
const NETRXF_EXTRA_INFO: u16 = 1 << 3;

type Page = Dma<[u8; 4096]>;

/// How many responses the backend says are ready, or `None` when it claims more than the
/// ring holds (Linux's netfront checks the same since XSA-391).
fn ready(prod: u32, cons: u32) -> Option<u32> {
    let n = prod.wrapping_sub(cons);
    (n <= RING_ENTRIES).then_some(n)
}

fn page() -> std::io::Result<Page> {
    Dma::new([0u8; 4096]).map_err(|e| std::io::Error::other(format!("{e}")))
}

fn grant(domid: u16, phys: usize, rw: bool) -> std::io::Result<(File, u32)> {
    let mode = if rw { "rw" } else { "ro" };
    let mut f = OpenOptions::new().read(true).open(format!(
        "/scheme/kernel.xen/gnttab/{domid}/{phys:#x}/{mode}"
    ))?;
    let mut s = String::new();
    f.read_to_string(&mut s)?;
    let r = s
        .trim()
        .parse()
        .map_err(|_| std::io::Error::other("bad grant ref"))?;
    Ok((f, r))
}

struct Granted {
    page: Page,
    gref: u32,
    _grant: File,
}

impl Granted {
    fn new(domid: u16, rw: bool) -> std::io::Result<Self> {
        let page = page()?;
        let (g, gref) = grant(domid, page.physical(), rw)?;
        Ok(Self {
            page,
            gref,
            _grant: g,
        })
    }
    fn get(&self, off: usize) -> u32 {
        unsafe { (self.page.as_ptr().add(off) as *const u32).read_volatile() }
    }
    fn set(&mut self, off: usize, v: u32) {
        unsafe { (self.page.as_mut_ptr().add(off) as *mut u32).write_volatile(v) }
    }
    fn ptr(&mut self, off: usize) -> *mut u8 {
        unsafe { self.page.as_mut_ptr().add(off) }
    }
    /// SHARED_RING_INIT: indexes 0, events 1.
    fn ring_init(&mut self) {
        self.set(0, 0);
        self.set(4, 1);
        self.set(8, 0);
        self.set(12, 1);
    }
}

pub struct NetFront {
    mac: [u8; 6],
    tx: Granted,
    rx: Granted,
    pub tx_ref: u32,
    pub rx_ref: u32,
    pub port: u32,
    pub evtchn: File,
    tx_bufs: Vec<Granted>,
    tx_free: Vec<u16>,
    tx_prod: u32,
    tx_cons: u32,
    rx_bufs: Vec<Granted>,
    rx_prod: u32,
    rx_cons: u32,
    /// Packets received and not yet read by the network stack.
    queue: VecDeque<Vec<u8>>,
    /// A packet whose first parts arrived with "more data" set.
    partial: Vec<u8>,
    /// The rest of the packet in `partial` is being dropped (too big).
    dropping: bool,
    dropped: u64,
    /// Buffers the backend holds now: only their ids are accepted in a response, once.
    tx_out: [bool; TX_BUFS],
    rx_out: [bool; RX_BUFS],
    /// The backend broke the ring protocol: the device is stopped.
    broken: bool,
}

impl NetFront {
    pub fn new(backend: u16, mac: [u8; 6]) -> std::io::Result<Self> {
        let mut tx = Granted::new(backend, true)?;
        let mut rx = Granted::new(backend, true)?;
        tx.ring_init();
        rx.ring_init();
        let evtchn = OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("/scheme/kernel.xen/evtchn/alloc/{backend}"))?;
        let mut buf = [0u8; 64];
        let n = libredox::call::fpath(std::os::fd::AsRawFd::as_raw_fd(&evtchn) as usize, &mut buf)
            .map_err(|e| std::io::Error::other(format!("{e}")))?;
        let path = String::from_utf8_lossy(&buf[..n]).to_string();
        let port: u32 = path
            .rsplit('/')
            .next()
            .and_then(|p| p.parse().ok())
            .ok_or_else(|| std::io::Error::other(format!("bad evtchn path {path}")))?;
        let tx_bufs = (0..TX_BUFS)
            .map(|_| Granted::new(backend, false))
            .collect::<std::io::Result<Vec<_>>>()?;
        let rx_bufs = (0..RX_BUFS)
            .map(|_| Granted::new(backend, true))
            .collect::<std::io::Result<Vec<_>>>()?;
        let mut nf = Self {
            mac,
            tx_ref: tx.gref,
            rx_ref: rx.gref,
            tx,
            rx,
            port,
            evtchn,
            tx_bufs,
            tx_free: (0..TX_BUFS as u16).rev().collect(),
            tx_prod: 0,
            tx_cons: 0,
            rx_bufs,
            rx_prod: 0,
            rx_cons: 0,
            queue: VecDeque::new(),
            partial: Vec::new(),
            dropping: false,
            dropped: 0,
            tx_out: [false; TX_BUFS],
            rx_out: [false; RX_BUFS],
            broken: false,
        };
        for id in 0..RX_BUFS as u16 {
            nf.post_rx(id);
        }
        nf.push_rx();
        Ok(nf)
    }

    fn notify(&mut self) {
        let _ = self.evtchn.write(&[0u8; 8]);
    }

    /// Put RX buffer `id` on the ring (not yet published).
    fn post_rx(&mut self, id: u16) {
        let gref = self.rx_bufs[id as usize].gref;
        let off = RING_START + (self.rx_prod % RING_ENTRIES) as usize * RX_ENTRY;
        let e = self.rx.ptr(off);
        unsafe {
            (e as *mut u16).write_volatile(id);
            (e.add(2) as *mut u16).write_volatile(0);
            (e.add(4) as *mut u32).write_volatile(gref);
        }
        self.rx_prod = self.rx_prod.wrapping_add(1);
        self.rx_out[id as usize] = true;
    }

    fn push_rx(&mut self) {
        fence(Ordering::Release);
        self.rx.set(0, self.rx_prod);
        fence(Ordering::SeqCst);
        self.notify();
    }

    /// The backend claimed more responses than the ring holds: stop using the device, as
    /// Linux's netfront does.
    fn fail(&mut self, ring: &str, prod: u32, cons: u32) {
        if !self.broken {
            log::error!(
                "xen-netfrontd: the backend claims {} {ring} responses (prod {prod}, cons {cons}), the ring holds {RING_ENTRIES}: device stopped",
                prod.wrapping_sub(cons)
            );
        }
        self.broken = true;
    }

    /// The backend answered for a buffer it doesn't hold (unknown or repeated id): stop using
    /// the device.
    fn bad_id(&mut self, ring: &str, id: usize) {
        if !self.broken {
            log::error!("xen-netfrontd: the backend answered {ring} id {id}, which it does not hold: device stopped");
        }
        self.broken = true;
    }

    /// Collect finished transmits and received packets. Call when the event channel fires.
    pub fn poll(&mut self) {
        self.reap_tx();
        if self.broken {
            return;
        }
        let mut reposted = false;
        loop {
            let prod = self.rx.get(8);
            fence(Ordering::Acquire);
            let Some(mut n) = ready(prod, self.rx_cons) else {
                return self.fail("rx", prod, self.rx_cons);
            };
            while n > 0 {
                let off = RING_START + (self.rx_cons % RING_ENTRIES) as usize * RX_ENTRY;
                let e = self.rx.ptr(off);
                let (id, offset, flags, status) = unsafe {
                    (
                        (e as *const u16).read_volatile(),
                        (e.add(2) as *const u16).read_volatile() as usize,
                        (e.add(4) as *const u16).read_volatile(),
                        (e.add(6) as *const i16).read_volatile(),
                    )
                };
                self.rx_cons = self.rx_cons.wrapping_add(1);
                n -= 1;
                let extra = flags & NETRXF_EXTRA_INFO != 0;
                if extra && n > 0 {
                    // Not negotiated; the next slot holds the extra info, skip it. Only a
                    // published slot: stepping past `prod` would run the loop ~2^32 times.
                    self.rx_cons = self.rx_cons.wrapping_add(1);
                    n -= 1;
                }
                let id = usize::from(id);
                if id >= RX_BUFS || !self.rx_out[id] {
                    // an id the backend doesn't hold is a ring violation, as in
                    // Linux since XSA-391: skipping it would leak the buffer it really holds.
                    return self.bad_id("rx", id);
                }
                self.rx_out[id] = false;
                if !extra && status > 0 && offset + status as usize <= 4096 {
                    self.take(id, offset, status as usize, flags & NETRXF_MORE_DATA != 0);
                } else {
                    self.partial.clear();
                    self.dropping = false;
                }
                self.post_rx(id as u16);
                reposted = true;
            }
            // RING_FINAL_CHECK_FOR_RESPONSES: ask to be notified at the next one.
            self.rx.set(12, self.rx_cons.wrapping_add(1));
            fence(Ordering::SeqCst);
            if self.rx.get(8) == self.rx_cons {
                break;
            }
        }
        if reposted {
            self.push_rx();
        }
    }

    /// One received part: add it to the packet being put together, and queue the packet
    /// once complete. A packet over MAX_PACKET, or beyond MAX_QUEUE packets not yet read,
    /// is dropped.
    fn take(&mut self, id: usize, offset: usize, len: usize, more: bool) {
        if !self.dropping && self.partial.len() + len <= MAX_PACKET {
            let data = &self.rx_bufs[id].page[offset..offset + len];
            self.partial.extend_from_slice(data);
        } else {
            self.partial.clear();
            self.dropping = true;
        }
        if more {
            return;
        }
        let pkt = std::mem::take(&mut self.partial);
        if std::mem::take(&mut self.dropping) || self.queue.len() >= MAX_QUEUE {
            self.dropped += 1;
            if self.dropped.is_power_of_two() {
                log::warn!(
                    "xen-netfrontd: {} received packets dropped so far (over {MAX_PACKET} bytes, or {MAX_QUEUE} not yet read)",
                    self.dropped
                );
            }
            return;
        }
        self.queue.push_back(pkt);
    }

    fn reap_tx(&mut self) {
        if self.broken {
            return;
        }
        loop {
            let prod = self.tx.get(8);
            fence(Ordering::Acquire);
            let Some(mut n) = ready(prod, self.tx_cons) else {
                return self.fail("tx", prod, self.tx_cons);
            };
            while n > 0 {
                let off = RING_START + (self.tx_cons % RING_ENTRIES) as usize * TX_ENTRY;
                let e = self.tx.ptr(off);
                let id = usize::from(unsafe { (e as *const u16).read_volatile() });
                self.tx_cons = self.tx_cons.wrapping_add(1);
                n -= 1;
                // Only a buffer in flight, and only once: a repeated id would let two
                // packets share one buffer and tx_free grow without end.
                if id < TX_BUFS && self.tx_out[id] {
                    self.tx_out[id] = false;
                    self.tx_free.push(id as u16);
                } else {
                    return self.bad_id("tx", id); // reject unknown TX id, as for RX
                }
            }
            self.tx.set(12, self.tx_cons.wrapping_add(1));
            fence(Ordering::SeqCst);
            if self.tx.get(8) == self.tx_cons {
                break;
            }
        }
    }
}

impl NetworkAdapter for NetFront {
    fn mac_address(&mut self) -> [u8; 6] {
        self.mac
    }

    fn available_for_read(&mut self) -> usize {
        self.queue.len()
    }

    fn read_packet(&mut self, buf: &mut [u8]) -> Result<Option<usize>> {
        if self.queue.is_empty() {
            self.poll();
        }
        let Some(pkt) = self.queue.pop_front() else {
            return Ok(None);
        };
        let n = pkt.len().min(buf.len());
        buf[..n].copy_from_slice(&pkt[..n]);
        Ok(Some(n))
    }

    fn write_packet(&mut self, buf: &[u8]) -> Result<usize> {
        if buf.len() > 4096 || self.broken {
            return Err(Error::new(EIO));
        }
        let start = std::time::Instant::now();
        let id = loop {
            if let Some(id) = self.tx_free.pop() {
                break id;
            }
            self.reap_tx();
            if self.broken || start.elapsed() > std::time::Duration::from_secs(2) {
                return Err(Error::new(EIO));
            }
            std::thread::yield_now();
        };
        self.tx_out[id as usize] = true;
        let b = &mut self.tx_bufs[id as usize];
        b.page[..buf.len()].copy_from_slice(buf);
        let gref = b.gref;
        let off = RING_START + (self.tx_prod % RING_ENTRIES) as usize * TX_ENTRY;
        let e = self.tx.ptr(off);
        unsafe {
            (e as *mut u32).write_volatile(gref);
            (e.add(4) as *mut u16).write_volatile(0); // offset
            (e.add(6) as *mut u16).write_volatile(0); // flags: checksum is complete
            (e.add(8) as *mut u16).write_volatile(id);
            (e.add(10) as *mut u16).write_volatile(buf.len() as u16);
        }
        self.tx_prod = self.tx_prod.wrapping_add(1);
        fence(Ordering::Release);
        self.tx.set(0, self.tx_prod);
        fence(Ordering::SeqCst);
        self.notify();
        Ok(buf.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // a backend claiming more responses than the ring holds stops the device.
    #[test]
    fn ready_counts_up_to_the_ring_and_refuses_more() {
        assert_eq!(ready(5, 5), Some(0));
        assert_eq!(ready(37, 5), Some(32.min(RING_ENTRIES)));
        assert_eq!(
            ready(5u32.wrapping_add(RING_ENTRIES), 5),
            Some(RING_ENTRIES)
        );
        assert_eq!(ready(5u32.wrapping_add(RING_ENTRIES + 1), 5), None);
        assert_eq!(ready(1_000_005, 5), None);
        assert_eq!(ready(0, 5), None); // cons ahead of prod
    }

    #[test]
    fn ready_across_the_u32_wrap() {
        let cons = u32::MAX - 1;
        assert_eq!(ready(cons.wrapping_add(4), cons), Some(4));
    }
}
