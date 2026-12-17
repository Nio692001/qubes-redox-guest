//! vchan: the data channel Qubes builds qubesdb and qrexec on, compatible with
//! Xen's libxenvchan (layout in xen/include/public/io/libxenvchan.h).
//!
//! A shared 4 KiB page holds two rings' indexes and sizes, a "live" byte and a
//! notification byte per side, and the grant references of ring pages that do
//! not fit in it:
//!
//! ```text
//!  0 left  cons u32, prod u32   (client writes, server reads)
//!  8 right cons u32, prod u32   (server writes, client reads)
//! 16 left_order u16, right_order u16   10: ring at 1024 in this page,
//!                                       11: at 2048, 12+: 2^(order-12) granted pages
//! 20 cli_live u8, srv_live u8          0 closed, 1 connected, 2 not yet connected
//! 22 cli_notify u8, srv_notify u8      bits 1 = notify on write, 2 = on read
//! 24 grants u32[]                      left's ring pages, then right's
//! ```
//!
//! The server allocates and grants the pages and an event channel and publishes
//! `<path>/ring-ref` and `<path>/event-channel` in xenstore; the client maps them.
//! Kernel side: /scheme/kernel.xen (gnttab, gntmap, evtchn/alloc, evtchn/bind);
//! xenstore through /scheme/xenbus.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::sync::atomic::{fence, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::dma::Dma;
use common::{physmap, MemoryType, Prot};
use syscall::data::TimeSpec;

const NOTIFY_WRITE: u8 = 1;
const NOTIFY_READ: u8 = 2;

fn err(m: impl Into<String>) -> io::Error {
    io::Error::other(m.into())
}

pub fn xs_read(path: &str) -> io::Result<String> {
    Ok(fs::read_to_string(format!("/scheme/xenbus/read/{path}"))?
        .trim_end_matches('\0')
        .trim()
        .to_string())
}

pub fn xs_write(path: &str, value: &str) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .open(format!("/scheme/xenbus/write/{path}"))?
        .write_all(value.as_bytes())
}

/// Set a node's xenstore permissions, e.g. "n5 r0" (owner 5, others none, 0 may read).
pub fn xs_set_perms(path: &str, perms: &str) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .open(format!("/scheme/xenbus/perms/{path}"))?
        .write_all(perms.as_bytes())
}

pub fn xs_rm(path: &str) -> io::Result<()> {
    File::open(format!("/scheme/xenbus/rm/{path}")).map(|_| ())
}

fn text_handle(path: &str) -> io::Result<(File, String)> {
    let mut f = OpenOptions::new().read(true).write(true).open(path)?;
    let mut s = String::new();
    f.read_to_string(&mut s)?;
    Ok((f, s.trim().to_string()))
}

fn fpath_port(f: &File) -> io::Result<u32> {
    let mut buf = [0u8; 64];
    let n = libredox::call::fpath(f.as_raw_fd() as usize, &mut buf)
        .map_err(|e| err(format!("fpath: {e}")))?;
    let p = String::from_utf8_lossy(&buf[..n]).to_string();
    p.rsplit('/')
        .next()
        .and_then(|x| x.parse().ok())
        .ok_or_else(|| err(format!("bad evtchn path {p}")))
}

/// A page we own and granted to `domid`.
struct OwnPage {
    page: Dma<[u8; 4096]>,
    gref: u32,
    _grant: File,
}

impl OwnPage {
    fn new(domid: u16) -> io::Result<Self> {
        let page = Dma::new([0u8; 4096]).map_err(|e| err(format!("dma: {e}")))?;
        let (g, r) = text_handle(&format!(
            "/scheme/kernel.xen/gnttab/{domid}/{:#x}/rw",
            page.physical()
        ))?;
        let gref = r.parse().map_err(|_| err("bad grant ref"))?;
        Ok(Self {
            page,
            gref,
            _grant: g,
        })
    }
    fn ptr(&mut self) -> *mut u8 {
        self.page.as_mut_ptr()
    }
}

/// A page `domid` granted us, mapped into this process.
struct PeerPage {
    ptr: *mut u8,
    _map: File,
}

impl PeerPage {
    fn map(domid: u16, gref: u32) -> io::Result<Self> {
        let (f, a) = text_handle(&format!("/scheme/kernel.xen/gntmap/{domid}/{gref}/rw"))?;
        let addr = u64::from_str_radix(a.trim_start_matches("0x"), 16)
            .map_err(|_| err(format!("bad map address {a}")))?;
        let ptr = unsafe {
            physmap(
                addr as usize,
                4096,
                Prot {
                    read: true,
                    write: true,
                },
                MemoryType::Writeback,
            )
        }
        .map_err(|e| err(format!("physmap {addr:#x}: {e}")))? as *mut u8;
        Ok(Self { ptr, _map: f })
    }
}

impl Drop for PeerPage {
    /// Unmap the page from this process before the grant mapping (`_map`) is closed: the
    /// kernel then reuses its grant-window slot for the next peer's page, which a stale
    /// mapping here would point at.
    fn drop(&mut self) {
        let _ = unsafe { libredox::call::munmap(self.ptr as *mut (), 4096) };
    }
}

struct Ring {
    /// Offset of this ring's cons/prod pair in the shared page (0 = left, 8 = right).
    idx: usize,
    /// Pages of ring data (one pointer for in-page rings, already offset).
    pages: Vec<*mut u8>,
    size: u32,
}

impl Ring {
    fn byte(&self, i: u32) -> *mut u8 {
        let off = (i % self.size) as usize;
        if self.pages.len() == 1 && self.size <= 4096 {
            unsafe { self.pages[0].add(off) }
        } else {
            unsafe { self.pages[off / 4096].add(off % 4096) }
        }
    }
}

event::user_data! {
    enum Wake {
        Evtchn,
        Timer,
        Other,
    }
}

/// Blocks a thread until the channel's event channel fires or a timer runs out,
/// instead of spinning on yield (one spinning thread keeps a 1-vCPU guest at
/// 100% CPU). The kernel's evtchn handles wake the event scheme when they fire.
struct Waiter {
    queue: event::EventQueue<Wake>,
    timer: File,
}

impl Waiter {
    fn new(evtchn: &File) -> io::Result<Self> {
        let queue =
            event::EventQueue::<Wake>::new().map_err(|e| err(format!("event queue: {e}")))?;
        let timer = OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("/scheme/time/{}", syscall::flag::CLOCK_MONOTONIC))?;
        queue
            .subscribe(
                evtchn.as_raw_fd() as usize,
                Wake::Evtchn,
                event::EventFlags::READ,
            )
            .map_err(|e| err(format!("subscribe evtchn: {e}")))?;
        queue
            .subscribe(
                timer.as_raw_fd() as usize,
                Wake::Timer,
                event::EventFlags::READ,
            )
            .map_err(|e| err(format!("subscribe timer: {e}")))?;
        Ok(Self { queue, timer })
    }

    /// Sleep until an event or `d` from now.
    fn sleep(&mut self, d: Duration) {
        let mut t = TimeSpec::default();
        if self.timer.read(&mut t).is_ok() {
            let ns = t.tv_nsec as u64 + d.subsec_nanos() as u64;
            t.tv_sec += d.as_secs() as i64 + (ns / 1_000_000_000) as i64;
            t.tv_nsec = (ns % 1_000_000_000) as i32;
            let _ = self.timer.write(&t);
        }
        let _ = self.queue.next();
    }
}

/// Lets other threads wake a thread sleeping in `Vchan::wait` (for example
/// threads reading a child's output): `Waker::wake` writes a byte to a pipe the
/// sleeper's event queue watches (`Vchan::watch`); the sleeper calls
/// `WakeReader::drain`. A counter tells drain how many bytes are surely there,
/// so its reads never block.
pub struct WakeReader {
    pipe: File,
    count: Arc<AtomicUsize>,
}

#[derive(Clone)]
pub struct Waker {
    pipe: Arc<File>,
    count: Arc<AtomicUsize>,
}

pub fn waker() -> io::Result<(WakeReader, Waker)> {
    let (r, w) = std::io::pipe()?;
    let count = Arc::new(AtomicUsize::new(0));
    Ok((
        WakeReader {
            pipe: File::from(std::os::fd::OwnedFd::from(r)),
            count: count.clone(),
        },
        Waker {
            pipe: Arc::new(File::from(std::os::fd::OwnedFd::from(w))),
            count,
        },
    ))
}

impl Waker {
    pub fn wake(&self) {
        if (&*self.pipe).write_all(&[1]).is_ok() {
            self.count.fetch_add(1, Ordering::AcqRel);
        }
    }
}

impl WakeReader {
    pub fn drain(&mut self) {
        let mut n = self.count.swap(0, Ordering::AcqRel);
        let mut b = [0u8; 64];
        while n > 0 {
            let k = n.min(b.len());
            if self.pipe.read_exact(&mut b[..k]).is_err() {
                return;
            }
            n -= k;
        }
    }
}

pub struct Vchan {
    /// Server: where the offer is published, until the client has connected.
    xs_path: Option<String>,
    waiter: Option<Waiter>,
    shared: *mut u8,
    server: bool,
    read: Ring,
    write: Ring,
    evtchn: File,
    pub port: u32,
    _own: Vec<OwnPage>,
    _peer: Vec<PeerPage>,
}

/// Bytes to read in a ring of `size` whose indexes the peer can write. More than the ring
/// holds means the peer broke it: report nothing, as libxenvchan does ("locking up the
/// ring is better than the alternatives").
fn ready_in(prod: u32, cons: u32, size: u32) -> u32 {
    let n = prod.wrapping_sub(cons);
    if n > size {
        0
    } else {
        n
    }
}

/// Free bytes in a ring of `size`; 0 when the indexes claim more than it holds (was an
/// underflow: a wrapped, huge free space in release builds, a panic in debug ones).
fn space_in(prod: u32, cons: u32, size: u32) -> u32 {
    size.saturating_sub(prod.wrapping_sub(cons))
}

fn order_for(min: usize) -> u16 {
    let mut o = 10u16;
    while (1usize << o) < min {
        o += 1;
    }
    o
}

impl Vchan {
    fn get32(&self, off: usize) -> u32 {
        unsafe { (self.shared.add(off) as *const u32).read_volatile() }
    }
    fn set32(&self, off: usize, v: u32) {
        unsafe { (self.shared.add(off) as *mut u32).write_volatile(v) }
    }
    fn byte(&self, off: usize) -> &AtomicU8 {
        unsafe { &*(self.shared.add(off) as *const AtomicU8) }
    }
    fn my_live(&self) -> usize {
        if self.server {
            21
        } else {
            20
        }
    }
    fn peer_live(&self) -> usize {
        if self.server {
            20
        } else {
            21
        }
    }
    /// The notify byte the peer reads to decide whether to wake us.
    fn peer_notify(&self) -> usize {
        if self.server {
            22
        } else {
            23
        }
    }
    /// The notify byte we read: what the peer asked to be woken for.
    fn my_notify(&self) -> usize {
        if self.server {
            23
        } else {
            22
        }
    }

    /// Tell the peer we wrote or read. libxenvchan only notifies when the peer
    /// asked (its notify flags), but a peer that has not asked yet (e.g. a server
    /// just after the client connected) would then sleep on data already there.
    /// An extra event only makes a libxenvchan peer look again, so always send one.
    fn kick(&mut self, bit: u8) {
        fence(Ordering::SeqCst);
        self.byte(self.my_notify())
            .fetch_and(!bit, Ordering::AcqRel);
        let _ = self.evtchn.write(&[0u8; 8]);
    }

    /// Server side: offer a channel to `domid` at xenstore `path` (relative paths
    /// are under this domain's home). Rings: at least `read_min` bytes to read,
    /// `write_min` to write. Returns once published; `wait_connected` waits for
    /// the client.
    pub fn server(domid: u16, path: &str, read_min: usize, write_min: usize) -> io::Result<Self> {
        let (lo, ro) = (order_for(read_min), order_for(write_min));
        if lo == ro && lo < 12 {
            return Err(err("only one ring may live in the shared page"));
        }
        let mut own = vec![OwnPage::new(domid)?];
        let shared = own[0].ptr();
        let mut grants: Vec<u32> = Vec::new();
        let mut make_ring = |order: u16,
                             idx: usize,
                             own: &mut Vec<OwnPage>,
                             grants: &mut Vec<u32>|
         -> io::Result<Ring> {
            let size = 1u32 << order;
            let pages = match order {
                10 => vec![unsafe { shared.add(1024) }],
                11 => vec![unsafe { shared.add(2048) }],
                _ => {
                    let mut v = Vec::new();
                    for _ in 0..(1usize << (order - 12)) {
                        let mut p = OwnPage::new(domid)?;
                        grants.push(p.gref);
                        v.push(p.ptr());
                        own.push(p);
                    }
                    v
                }
            };
            Ok(Ring { idx, pages, size })
        };
        let read = make_ring(lo, 0, &mut own, &mut grants)?;
        let write = make_ring(ro, 8, &mut own, &mut grants)?;
        if 24 + grants.len() * 4 > 1024 {
            return Err(err("rings too large for the grant list"));
        }
        unsafe {
            (shared.add(16) as *mut u16).write_volatile(lo);
            (shared.add(18) as *mut u16).write_volatile(ro);
            for (i, g) in grants.iter().enumerate() {
                (shared.add(24 + i * 4) as *mut u32).write_volatile(*g);
            }
            shared.add(20).write_volatile(2); // cli_live: not yet connected
            shared.add(21).write_volatile(1); // srv_live
                                              // Ask for a notification on the peer's first write in both directions.
            shared.add(22).write_volatile(NOTIFY_WRITE);
            shared.add(23).write_volatile(NOTIFY_WRITE);
        }
        let evtchn = OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("/scheme/kernel.xen/evtchn/alloc/{domid}"))?;
        let port = fpath_port(&evtchn)?;
        // if this process dies without Drop (killed), the kernel clears srv_live
        // (byte 21) and signals the peer, as libxenvchan's gntalloc UNMAP_NOTIFY does;
        // otherwise the peer never learns the server is gone. Best effort: an old kernel
        // refuses the write, and the vchan works as before.
        if let Err(e) = (&own[0]._grant).write_all(format!("notify 21 {port}").as_bytes()) {
            eprintln!("xen-vchan: no unmap-notify for the shared page ({e}); a killed server won't be seen as gone");
        }
        fence(Ordering::SeqCst);
        let ring_ref = own[0].gref;
        // As libxenvchan: only we and the peer may read the offer. Without the
        // read permission a peer other than dom0 can't see it and never connects.
        let me: u32 = xs_read("domid")
            .ok()
            .and_then(|d| d.parse().ok())
            .unwrap_or(0);
        let perms = format!("n{me} r{domid}");
        xs_write(&format!("{path}/ring-ref"), &ring_ref.to_string())?;
        xs_set_perms(&format!("{path}/ring-ref"), &perms)?;
        xs_write(&format!("{path}/event-channel"), &port.to_string())?;
        xs_set_perms(&format!("{path}/event-channel"), &perms)?;
        Ok(Self {
            xs_path: Some(path.to_string()),
            waiter: None,
            shared,
            server: true,
            read,
            write,
            evtchn,
            port,
            _own: own,
            _peer: Vec::new(),
        })
    }

    /// Largest ring order the client side maps from a peer: 16 = 64 KiB, 16 pages.
    pub const MAX_CLIENT_ORDER: u16 = 16;

    /// Client side: connect to the channel domain `domid` published at xenstore `path`.
    pub fn client(domid: u16, path: &str) -> io::Result<Self> {
        let gref: u32 = xs_read(&format!("{path}/ring-ref"))?
            .parse()
            .map_err(|_| err("bad ring-ref"))?;
        let rport: u32 = xs_read(&format!("{path}/event-channel"))?
            .parse()
            .map_err(|_| err("bad event-channel"))?;
        let mut peer = vec![PeerPage::map(domid, gref)?];
        let shared = peer[0].ptr;
        let (lo, ro) = unsafe {
            (
                (shared.add(16) as *const u16).read_volatile(),
                (shared.add(18) as *const u16).read_volatile(),
            )
        };
        let mut gi = 0usize;
        let mut map_ring = |order: u16, idx: usize, peer: &mut Vec<PeerPage>| -> io::Result<Ring> {
            let size = 1u32 << order;
            let pages = match order {
                10 => vec![unsafe { shared.add(1024) }],
                11 => vec![unsafe { shared.add(2048) }],
                // the client maps the peer's ring pages from the guest's one shared grant-map
                // window (1024 slots). A hostile caller could offer order-20 rings (256 pages each) on a
                // call it keeps open and fill the window for every later vchan, dom0's included. qrexec's
                // rings are 64 KiB (order 16) and qubesdb's 4 KiB, so pages beyond order 16 are refused.
                o if (12..=Self::MAX_CLIENT_ORDER).contains(&o) => {
                    let mut v = Vec::new();
                    for _ in 0..(1usize << (o - 12)) {
                        let g = unsafe { (shared.add(24 + gi * 4) as *const u32).read_volatile() };
                        gi += 1;
                        let p = PeerPage::map(domid, g)?;
                        v.push(p.ptr);
                        peer.push(p);
                    }
                    v
                }
                o => return Err(err(format!("unsupported ring order {o}"))),
            };
            Ok(Ring { idx, pages, size })
        };
        let write = map_ring(lo, 0, &mut peer)?; // left: client writes
        let read = map_ring(ro, 8, &mut peer)?; // right: client reads
        let evtchn = OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("/scheme/kernel.xen/evtchn/bind/{domid}/{rport}"))?;
        let port = fpath_port(&evtchn)?;
        // the client side of the same notify. If this process dies without Drop,
        // the kernel clears cli_live (byte 20) in the peer's page before unmapping it and
        // signals the peer, as libxenvchan's gntdev UNMAP_NOTIFY does. Best effort: an old
        // kernel refuses the write, and the vchan works as before.
        if let Err(e) = (&peer[0]._map).write_all(format!("notify 20 {port}").as_bytes()) {
            eprintln!("xen-vchan: no unmap-notify for the peer page ({e}); a killed client won't be seen as gone");
        }
        let mut v = Self {
            xs_path: None,
            waiter: None,
            shared,
            server: false,
            read,
            write,
            evtchn,
            port,
            _own: Vec::new(),
            _peer: peer,
        };
        v.byte(20).store(1, Ordering::SeqCst); // cli_live
        let _ = v.evtchn.write(&[0u8; 8]);
        Ok(v)
    }

    /// Send the peer an event without having read or written. Event channels
    /// keep one pending bit, so a peer can miss a notification that arrived
    /// together with an earlier one; a waiting side can nudge it again.
    pub fn notify_peer(&mut self) {
        let _ = self.evtchn.write(&[0u8; 8]);
    }

    pub fn peer_state(&self) -> u8 {
        self.byte(self.peer_live()).load(Ordering::Acquire)
    }
    pub fn is_open(&self) -> bool {
        self.peer_state() == 1 && self.byte(self.my_live()).load(Ordering::Acquire) == 1
    }

    /// Wait (yielding) until the peer is connected.
    pub fn wait_connected(&mut self, timeout: Duration) -> bool {
        let start = Instant::now();
        while self.peer_state() != 1 {
            if start.elapsed() > timeout {
                return false;
            }
            self.block(Duration::from_secs(1).min(timeout));
        }
        self.unpublish();
        true
    }

    /// Server: remove the offer from xenstore (as Qubes's libvchan does once the
    /// client is in), and the peer's directory if it is now empty; else entries
    /// pile up against the domain's xenstore quota.
    fn unpublish(&mut self) {
        if let Some(p) = self.xs_path.take() {
            let _ = xs_rm(&p);
            if let Some((parent, _)) = p.rsplit_once('/') {
                if fs::read_to_string(format!("/scheme/xenbus/list/{parent}"))
                    .map(|s| s.trim().is_empty())
                    .unwrap_or(false)
                {
                    let _ = xs_rm(parent);
                }
            }
        }
    }

    /// Sleep until the event channel fires or `d` passes (the timer is a safety
    /// net for a missed event). Falls back to yielding if no queue can be made.
    /// Also wake `wait` when `r`'s Waker is woken.
    pub fn watch(&mut self, r: &WakeReader) -> io::Result<()> {
        if self.waiter.is_none() {
            self.waiter = Some(Waiter::new(&self.evtchn)?);
        }
        let w = self.waiter.as_mut().unwrap();
        w.queue
            .subscribe(
                r.pipe.as_raw_fd() as usize,
                Wake::Other,
                event::EventFlags::READ,
            )
            .map_err(|e| err(format!("subscribe waker: {e}")))
    }

    pub fn block(&mut self, d: Duration) {
        if self.waiter.is_none() {
            self.waiter = Waiter::new(&self.evtchn).ok();
        }
        match self.waiter.as_mut() {
            Some(w) => w.sleep(d),
            None => std::thread::yield_now(),
        }
    }

    pub fn data_ready(&self) -> u32 {
        fence(Ordering::Acquire);
        ready_in(
            self.get32(self.read.idx + 4),
            self.get32(self.read.idx),
            self.read.size,
        )
    }
    pub fn buffer_space(&self) -> u32 {
        fence(Ordering::Acquire);
        space_in(
            self.get32(self.write.idx + 4),
            self.get32(self.write.idx),
            self.write.size,
        )
    }

    /// Read what is there, up to `buf.len()`; 0 if nothing.
    pub fn read(&mut self, buf: &mut [u8]) -> usize {
        let n = (self.data_ready() as usize).min(buf.len());
        if n == 0 {
            return 0;
        }
        let cons = self.get32(self.read.idx);
        for (i, b) in buf[..n].iter_mut().enumerate() {
            *b = unsafe { self.read.byte(cons.wrapping_add(i as u32)).read_volatile() };
        }
        fence(Ordering::SeqCst);
        self.set32(self.read.idx, cons.wrapping_add(n as u32));
        self.kick(NOTIFY_READ);
        n
    }

    /// Write as much as fits; returns how much.
    pub fn write(&mut self, data: &[u8]) -> usize {
        let n = (self.buffer_space() as usize).min(data.len());
        if n == 0 {
            return 0;
        }
        let prod = self.get32(self.write.idx + 4);
        for (i, b) in data[..n].iter().enumerate() {
            unsafe {
                self.write
                    .byte(prod.wrapping_add(i as u32))
                    .write_volatile(*b)
            };
        }
        fence(Ordering::SeqCst);
        self.set32(self.write.idx + 4, prod.wrapping_add(n as u32));
        self.kick(NOTIFY_WRITE);
        n
    }

    /// Ask the peer to wake us on its next read and write, then wait (yielding)
    /// until something changes or `timeout` passes.
    pub fn wait(&mut self, timeout: Duration) {
        self.byte(self.peer_notify())
            .fetch_or(NOTIFY_READ | NOTIFY_WRITE, Ordering::AcqRel);
        fence(Ordering::SeqCst);
        let (r, s, live) = (self.data_ready(), self.buffer_space(), self.peer_state());
        // Sleep once: until the event channel fires, a watched Waker is woken
        // or the timeout passes. Callers loop; an early return is harmless.
        if self.data_ready() == r && self.buffer_space() == s && self.peer_state() == live {
            self.block(timeout);
        }
    }

    /// Write all of `data`, waiting while the ring is full. Fails if the peer goes away.
    pub fn send(&mut self, mut data: &[u8], timeout: Duration) -> io::Result<()> {
        let start = Instant::now();
        while !data.is_empty() {
            let n = self.write(data);
            data = &data[n..];
            if n == 0 {
                if self.peer_state() == 0 {
                    return Err(err("peer closed"));
                }
                if start.elapsed() > timeout {
                    return Err(err("send timed out"));
                }
                self.wait(Duration::from_millis(100));
            }
        }
        Ok(())
    }
}

impl Drop for Vchan {
    fn drop(&mut self) {
        self.unpublish();
        self.byte(self.my_live()).store(0, Ordering::SeqCst);
        let _ = self.evtchn.write(&[0u8; 8]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // peer-written indexes that claim more than the ring holds give 0.
    #[test]
    fn ready_and_space_normal_empty_full() {
        assert_eq!((ready_in(10, 4, 1024), space_in(10, 4, 1024)), (6, 1018));
        assert_eq!((ready_in(4, 4, 1024), space_in(4, 4, 1024)), (0, 1024));
        assert_eq!(
            (ready_in(1028, 4, 1024), space_in(1028, 4, 1024)),
            (1024, 0)
        );
    }

    #[test]
    fn ready_and_space_across_the_u32_wrap() {
        let cons = u32::MAX - 2;
        let prod = cons.wrapping_add(10);
        assert_eq!(
            (ready_in(prod, cons, 1024), space_in(prod, cons, 1024)),
            (10, 1014)
        );
    }

    #[test]
    fn ready_and_space_overfilled_or_cons_ahead() {
        assert_eq!((ready_in(2000, 0, 1024), space_in(2000, 0, 1024)), (0, 0));
        assert_eq!((ready_in(0, 5, 1024), space_in(0, 5, 1024)), (0, 0));
    }

    #[test]
    fn order_for_stays_in_libxenvchans_range_for_small_rings() {
        assert_eq!(order_for(0), 10);
        assert_eq!(order_for(1024), 10);
        assert_eq!(order_for(1025), 11);
        assert_eq!(order_for(65536), 16);
    }
}
