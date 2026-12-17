//! The blkif ring (xen/include/public/io/blkif.h, ring.h), x86_64 layout.
//!
//! Shared ring page: req_prod, req_event, rsp_prod, rsp_event (u32 each),
//! 48 bytes padding, then 32 entries of 112 bytes (a request or a response).
//! A request carries up to 11 segments (BLKIF_MAX_SEGMENTS_PER_REQUEST), one
//! 4 KiB bounce page each; the 11 pages are granted once, when the ring is
//! made, and reused. One request is in flight at a time.
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::sync::atomic::{fence, Ordering};
use std::time::{Duration, Instant};

use common::dma::Dma;
use syscall::error::{Error, Result, EIO, ETIMEDOUT};

const RING_ENTRIES: u32 = 32;
const ENTRY_SIZE: usize = 112;
const RING_START: usize = 64;
const OP_READ: u8 = 0;
const OP_WRITE: u8 = 1;
/// Segments per request without indirect descriptors (blkif.h).
pub const MAX_SEGMENTS: usize = 11;
/// The most one request moves: 11 pages of 4 KiB.
pub const MAX_IO: usize = MAX_SEGMENTS * 4096;

pub struct BlkRing {
    page: Dma<[u8; 4096]>,
    data: Vec<Dma<[u8; 4096]>>,
    _ring_grant: File,
    _data_grants: Vec<File>,
    data_refs: Vec<u32>,
    pub ring_ref: u32,
    pub port: u32,
    evtchn: File,
    vdev: u16,
    req_prod: u32,
    rsp_cons: u32,
    next_id: u64,
}

fn grant(domid: u16, phys: usize) -> std::io::Result<(File, u32)> {
    let mut f = OpenOptions::new()
        .read(true)
        .open(format!("/scheme/kernel.xen/gnttab/{domid}/{phys:#x}/rw"))?;
    let mut s = String::new();
    f.read_to_string(&mut s)?;
    let r = s
        .trim()
        .parse()
        .map_err(|_| std::io::Error::other("bad grant ref"))?;
    Ok((f, r))
}

impl BlkRing {
    pub fn new(backend: u16, vdev: u16) -> std::io::Result<Self> {
        let page = Dma::new([0u8; 4096]).map_err(|e| std::io::Error::other(format!("{e}")))?;
        let (ring_grant, ring_ref) = grant(backend, page.physical())?;
        let mut data = Vec::with_capacity(MAX_SEGMENTS);
        let mut data_grants = Vec::with_capacity(MAX_SEGMENTS);
        let mut data_refs = Vec::with_capacity(MAX_SEGMENTS);
        for _ in 0..MAX_SEGMENTS {
            let d = Dma::new([0u8; 4096]).map_err(|e| std::io::Error::other(format!("{e}")))?;
            let (g, r) = grant(backend, d.physical())?;
            data.push(d);
            data_grants.push(g);
            data_refs.push(r);
        }
        let evtchn = OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("/scheme/kernel.xen/evtchn/alloc/{backend}"))?;
        let mut buf = [0u8; 64];
        let n = libredox::call::fpath(evtchn_raw(&evtchn), &mut buf)
            .map_err(|e| std::io::Error::other(format!("{e}")))?;
        let path = String::from_utf8_lossy(&buf[..n]).to_string();
        let port: u32 = path
            .rsplit('/')
            .next()
            .and_then(|p| p.parse().ok())
            .ok_or_else(|| std::io::Error::other(format!("bad evtchn path {path}")))?;
        let mut r = Self {
            page,
            data,
            _ring_grant: ring_grant,
            _data_grants: data_grants,
            data_refs,
            ring_ref,
            port,
            evtchn,
            vdev,
            req_prod: 0,
            rsp_cons: 0,
            next_id: 1,
        };
        // SHARED_RING_INIT: indexes 0, events 1.
        r.set(0, 0);
        r.set(4, 1);
        r.set(8, 0);
        r.set(12, 1);
        Ok(r)
    }

    fn get(&self, off: usize) -> u32 {
        unsafe { (self.page.as_ptr().add(off) as *const u32).read_volatile() }
    }
    fn set(&mut self, off: usize, v: u32) {
        unsafe { (self.page.as_mut_ptr().add(off) as *mut u32).write_volatile(v) }
    }
    fn entry(&mut self, idx: u32) -> *mut u8 {
        unsafe {
            self.page
                .as_mut_ptr()
                .add(RING_START + (idx % RING_ENTRIES) as usize * ENTRY_SIZE)
        }
    }
    fn fired(&mut self) -> u64 {
        let mut b = [0u8; 8];
        match self.evtchn.read(&mut b) {
            Ok(8) => u64::from_ne_bytes(b),
            _ => 0,
        }
    }

    /// One read or write of up to MAX_IO bytes at `sector` (a part sector is rounded up,
    /// as before: only `buf.len()` bytes are copied back),
    /// as one request of up to 11 segments. A longer buffer is refused (EIO): the
    /// caller splits at MAX_IO.
    pub fn io(&mut self, write: bool, sector: u64, buf: &mut [u8]) -> Result<()> {
        if self.req_prod.wrapping_sub(self.rsp_cons) >= RING_ENTRIES {
            // Unanswered requests fill the ring; a new one would overwrite one of them.
            log::warn!("xen-blkfrontd: {RING_ENTRIES} requests unanswered; disk stopped");
            return Err(Error::new(EIO));
        }
        let len = buf.len();
        if len == 0 || len > MAX_IO {
            log::warn!("xen-blkfrontd: request of {len} bytes refused (1 to {MAX_IO})");
            return Err(Error::new(EIO));
        }
        let nseg = len.div_ceil(4096);
        if write {
            for (i, d) in self.data.iter_mut().take(nseg).enumerate() {
                let n = (len - i * 4096).min(4096);
                d[..n].copy_from_slice(&buf[i * 4096..i * 4096 + n]);
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        let (vdev, req_prod) = (self.vdev, self.req_prod);
        let refs: [u32; MAX_SEGMENTS] = core::array::from_fn(|i| self.data_refs[i]);
        let e = self.entry(req_prod);
        unsafe {
            std::ptr::write_bytes(e, 0, ENTRY_SIZE);
            e.write_volatile(if write { OP_WRITE } else { OP_READ });
            e.add(1).write_volatile(nseg as u8); // nr_segments, 1..=11
            (e.add(2) as *mut u16).write_volatile(vdev);
            (e.add(8) as *mut u64).write_volatile(id);
            (e.add(16) as *mut u64).write_volatile(sector);
            for (i, gref) in refs.iter().enumerate().take(nseg) {
                // seg[i]: gref u32, first_sect u8, last_sect u8, pad u16 (8 bytes from 24)
                let s = e.add(24 + 8 * i);
                let n = (len - i * 4096).min(4096);
                (s as *mut u32).write_volatile(*gref);
                s.add(4).write_volatile(0); // first_sect
                s.add(5).write_volatile((n.div_ceil(512) - 1) as u8); // last_sect, 0..=7
            }
        }
        fence(Ordering::Release);
        self.req_prod = req_prod.wrapping_add(1);
        self.set(0, self.req_prod);
        fence(Ordering::SeqCst);
        let _ = self.evtchn.write(&[0u8; 8]);

        // Take answers until ours. A late answer to a request that timed out comes first;
        // taken for this one, it would put every later answer one off.
        let start = Instant::now();
        let mut seen = self.fired();
        loop {
            let prod = self.get(8);
            fence(Ordering::Acquire);
            let ready = prod.wrapping_sub(self.rsp_cons);
            if ready > self.req_prod.wrapping_sub(self.rsp_cons) {
                // More answers than requests: the backend broke the ring.
                log::warn!(
                    "xen-blkfrontd: the backend claims {ready} answers for {} requests",
                    self.req_prod.wrapping_sub(self.rsp_cons)
                );
                return Err(Error::new(EIO));
            }
            if ready == 0 {
                if start.elapsed() > Duration::from_secs(10) {
                    return Err(Error::new(ETIMEDOUT));
                }
                let now = self.fired();
                if now == seen {
                    std::thread::yield_now();
                }
                seen = now;
                continue;
            }
            let e = self.entry(self.rsp_cons);
            let (rid, status) = unsafe {
                (
                    (e as *const u64).read_volatile(),
                    (e.add(10) as *const i16).read_volatile(),
                )
            };
            self.rsp_cons = self.rsp_cons.wrapping_add(1);
            self.set(12, self.rsp_cons.wrapping_add(1)); // rsp_event: wake us for the next one
            if rid != id {
                log::warn!(
                    "xen-blkfrontd: a late answer (id {rid}) skipped while waiting for {id}"
                );
                continue;
            }
            if status != 0 {
                log::warn!(
                    "xen-blkfrontd: request {id} (sector {sector}, {nseg} segments) answered status {status}"
                );
                return Err(Error::new(EIO));
            }
            break;
        }
        if !write {
            for (i, d) in self.data.iter().take(nseg).enumerate() {
                let n = (len - i * 4096).min(4096);
                buf[i * 4096..i * 4096 + n].copy_from_slice(&d[..n]);
            }
        }
        Ok(())
    }
}

fn evtchn_raw(f: &File) -> usize {
    use std::os::fd::AsRawFd;
    f.as_raw_fd() as usize
}
