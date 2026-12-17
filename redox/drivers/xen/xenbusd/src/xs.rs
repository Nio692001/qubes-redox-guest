//! The xenstore wire protocol over the shared ring page
//! (xen/include/public/io/xs_wire.h): requests and responses are a 16-byte
//! header (type, req_id, tx_id, len) followed by `len` bytes of payload.
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::sync::atomic::{fence, Ordering};
use std::time::{Duration, Instant};

pub const XS_DIRECTORY: u32 = 1;
pub const XS_READ: u32 = 2;
pub const XS_WATCH: u32 = 4;
pub const XS_UNWATCH: u32 = 5;
pub const XS_WRITE: u32 = 11;
pub const XS_RM: u32 = 13;
pub const XS_SET_PERMS: u32 = 14;
pub const XS_ERROR: u32 = 16;
pub const XS_WATCH_EVENT: u32 = 15;

const RING_SIZE: u32 = 1024;
/// Largest message body xenstored sends (xs_wire.h XENSTORE_PAYLOAD_MAX); Linux's xenbus
/// refuses a longer one the same way.
const PAYLOAD_MAX: usize = 4096;
const REQ: usize = 0;
const RSP: usize = 1024;
const REQ_CONS: usize = 2048;
const REQ_PROD: usize = 2052;
const RSP_CONS: usize = 2056;
const RSP_PROD: usize = 2060;

pub struct Xenstore {
    page: *mut u8,
    evtchn: File,
    next_id: u32,
    /// Watch events received and not yet collected: (path, token).
    pub events: Vec<(String, String)>,
}

#[derive(Debug)]
pub enum XsError {
    Timeout,
    Server(String),
    Io(std::io::Error),
}

impl Xenstore {
    /// `page`: the xenstore ring, mapped read-write. `port`: its event channel.
    pub fn new(page: *mut u8, port: u32) -> std::io::Result<Self> {
        let evtchn = OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("/scheme/kernel.xen/evtchn/{port}"))?;
        Ok(Self {
            page,
            evtchn,
            next_id: 1,
            events: Vec::new(),
        })
    }

    /// The event channel's file descriptor, for an event queue: it becomes
    /// readable when xenstored signals (replies and watch events).
    pub fn evtchn_fd(&self) -> usize {
        use std::os::fd::AsRawFd;
        self.evtchn.as_raw_fd() as usize
    }

    fn get(&self, off: usize) -> u32 {
        unsafe { (self.page.add(off) as *const u32).read_volatile() }
    }
    fn set(&self, off: usize, v: u32) {
        unsafe { (self.page.add(off) as *mut u32).write_volatile(v) }
    }
    fn notify(&mut self) {
        let _ = self.evtchn.write(&[0u8; 8]);
    }
    fn fired(&mut self) -> u64 {
        let mut b = [0u8; 8];
        match self.evtchn.read(&mut b) {
            Ok(8) => u64::from_ne_bytes(b),
            _ => 0,
        }
    }

    /// Wait until `ready` holds or 5 s pass, sleeping between event-channel checks.
    fn wait(&mut self, ready: impl Fn(&Self) -> bool) -> Result<(), XsError> {
        let start = Instant::now();
        let mut seen = self.fired();
        while !ready(self) {
            if start.elapsed() > Duration::from_secs(5) {
                return Err(XsError::Timeout);
            }
            // Yield rather than sleep: short nanosleeps were seen never to wake
            // on this kernel (stage 2d, xenbusd stuck in state "S"). Replies take
            // microseconds, so yielding costs little.
            let now = self.fired();
            if now == seen {
                std::thread::yield_now();
            }
            seen = now;
        }
        Ok(())
    }

    fn put(&mut self, mut data: &[u8]) -> Result<(), XsError> {
        while !data.is_empty() {
            self.wait(|s| s.get(REQ_PROD).wrapping_sub(s.get(REQ_CONS)) < RING_SIZE)?;
            fence(Ordering::Acquire);
            let prod = self.get(REQ_PROD);
            let free = (RING_SIZE - prod.wrapping_sub(self.get(REQ_CONS))) as usize;
            let n = free.min(data.len());
            for (i, &b) in data[..n].iter().enumerate() {
                let idx = (prod.wrapping_add(i as u32) % RING_SIZE) as usize;
                unsafe { self.page.add(REQ + idx).write_volatile(b) };
            }
            fence(Ordering::Release);
            self.set(REQ_PROD, prod.wrapping_add(n as u32));
            self.notify();
            data = &data[n..];
        }
        Ok(())
    }

    fn take(&mut self, len: usize) -> Result<Vec<u8>, XsError> {
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            self.wait(|s| s.get(RSP_PROD) != s.get(RSP_CONS))?;
            fence(Ordering::Acquire);
            let mut cons = self.get(RSP_CONS);
            let prod = self.get(RSP_PROD);
            while cons != prod && out.len() < len {
                let idx = (cons % RING_SIZE) as usize;
                out.push(unsafe { self.page.add(RSP + idx).read_volatile() });
                cons = cons.wrapping_add(1);
            }
            fence(Ordering::Release);
            self.set(RSP_CONS, cons);
            self.notify();
        }
        Ok(out)
    }

    /// Read one whole message off the ring: (type, req_id, body).
    fn message(&mut self) -> Result<(u32, u32, Vec<u8>), XsError> {
        let h = self.take(16)?;
        let word = |i: usize| u32::from_le_bytes(h[i * 4..i * 4 + 4].try_into().unwrap());
        let (rty, rid, len) = (word(0), word(1), word(3) as usize);
        if len > PAYLOAD_MAX {
            log::error!("xenbusd: xenstored sent a {len}-byte message (at most {PAYLOAD_MAX})");
            return Err(XsError::Io(std::io::Error::other(
                "xenstore message too long",
            )));
        }
        let body = self.take(len)?;
        Ok((rty, rid, body))
    }

    fn keep_event(&mut self, body: &[u8]) {
        let mut parts = body
            .split(|&c| c == 0)
            .map(|s| String::from_utf8_lossy(s).to_string());
        let path = parts.next().unwrap_or_default();
        let token = parts.next().unwrap_or_default();
        self.events.push((path, token));
    }

    /// Collect any watch events already on the ring, without waiting.
    pub fn pump(&mut self) {
        while self.get(RSP_PROD).wrapping_sub(self.get(RSP_CONS)) >= 16 {
            match self.message() {
                Ok((XS_WATCH_EVENT, _, body)) => self.keep_event(&body),
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }

    /// One request, one reply. Watch events that arrive in between are kept in `events`.
    pub fn request(&mut self, ty: u32, payload: &[u8]) -> Result<Vec<u8>, XsError> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let mut msg = Vec::with_capacity(16 + payload.len());
        for v in [ty, id, 0, payload.len() as u32] {
            msg.extend_from_slice(&v.to_le_bytes());
        }
        msg.extend_from_slice(payload);
        self.put(&msg)?;
        loop {
            let (rty, rid, body) = self.message()?;
            if rty == XS_WATCH_EVENT {
                self.keep_event(&body);
                continue;
            }
            if rid != id {
                continue;
            }
            if rty == XS_ERROR {
                let e = String::from_utf8_lossy(&body)
                    .trim_end_matches('\0')
                    .to_string();
                return Err(XsError::Server(e));
            }
            return Ok(body);
        }
    }

    fn two(a: &str, b: &[u8]) -> Vec<u8> {
        let mut p = a.as_bytes().to_vec();
        p.push(0);
        p.extend_from_slice(b);
        p
    }

    pub fn write(&mut self, path: &str, value: &[u8]) -> Result<(), XsError> {
        self.request(XS_WRITE, &Self::two(path, value)).map(|_| ())
    }

    pub fn rm(&mut self, path: &str) -> Result<(), XsError> {
        let mut p = path.as_bytes().to_vec();
        p.push(0);
        self.request(XS_RM, &p).map(|_| ())
    }

    /// `perms`: e.g. ["n5", "r0"] (owner 5, others none; domain 0 may read).
    pub fn set_perms(&mut self, path: &str, perms: &[&str]) -> Result<(), XsError> {
        let mut p = path.as_bytes().to_vec();
        p.push(0);
        for x in perms {
            p.extend_from_slice(x.as_bytes());
            p.push(0);
        }
        self.request(XS_SET_PERMS, &p).map(|_| ())
    }

    pub fn watch(&mut self, path: &str, token: &str) -> Result<(), XsError> {
        let mut p = Self::two(path, token.as_bytes());
        p.push(0);
        self.request(XS_WATCH, &p).map(|_| ())
    }

    pub fn unwatch(&mut self, path: &str, token: &str) -> Result<(), XsError> {
        let mut p = Self::two(path, token.as_bytes());
        p.push(0);
        self.request(XS_UNWATCH, &p).map(|_| ())
    }

    pub fn read(&mut self, path: &str) -> Result<String, XsError> {
        let mut p = path.as_bytes().to_vec();
        p.push(0);
        let b = self.request(XS_READ, &p)?;
        Ok(String::from_utf8_lossy(&b)
            .trim_end_matches('\0')
            .to_string())
    }

    pub fn directory(&mut self, path: &str) -> Result<Vec<String>, XsError> {
        let mut p = path.as_bytes().to_vec();
        p.push(0);
        let b = self.request(XS_DIRECTORY, &p)?;
        Ok(b.split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).to_string())
            .collect())
    }
}
