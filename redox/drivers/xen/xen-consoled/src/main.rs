//! xen-consoled: the Xen PV console as a userspace driver .
//!
//! Maps the console ring page (HVM param console-pfn), binds its event channel
//! through kernel.xen (once bound, the kernel leaves console input alone) and
//! serves the `xencons` scheme: reading takes what dom0 typed (`xl console`),
//! writing puts text on the ring. getty runs on /scheme/xencons/0, so the PV
//! console gives a login without any emulated serial port.
//!
//! Ring layout (xen/include/public/io/console.h): in[1024], out[2048], then
//! in_cons, in_prod, out_cons, out_prod (u32 each).
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::sync::atomic::{fence, Ordering};

use common::{physmap, MemoryType, Prot};
use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult, Response, SignalBehavior, Socket};
use scheme_utils::{FpathWriter, ReadinessBased};
use syscall::error::*;
use syscall::schemev2::NewFdFlags;
use syscall::{EventFlags, MODE_CHR};

const IN: usize = 0;
const IN_SIZE: u32 = 1024;
const OUT: usize = 1024;
const OUT_SIZE: u32 = 2048;
const IN_CONS: usize = 3072;
const IN_PROD: usize = 3076;
const OUT_CONS: usize = 3080;
const OUT_PROD: usize = 3084;

const ROOT: usize = 1;

fn param(name: &str) -> Option<u64> {
    fs::read_to_string(format!("/scheme/kernel.xen/param/{name}"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

struct Console {
    ring: *mut u8,
    evtchn: File,
}

impl Console {
    fn get(&self, off: usize) -> u32 {
        unsafe { (self.ring.add(off) as *const u32).read_volatile() }
    }
    fn set(&self, off: usize, v: u32) {
        unsafe { (self.ring.add(off) as *mut u32).write_volatile(v) }
    }
    fn notify(&mut self) {
        let _ = self.evtchn.write(&[0u8; 8]);
    }
    fn input_pending(&self) -> bool {
        self.get(IN_PROD) != self.get(IN_CONS)
    }
    fn read(&mut self, buf: &mut [u8]) -> usize {
        let mut cons = self.get(IN_CONS);
        let prod = self.get(IN_PROD);
        fence(Ordering::Acquire);
        let mut n = 0;
        while cons != prod && n < buf.len() {
            buf[n] = unsafe {
                self.ring
                    .add(IN + (cons % IN_SIZE) as usize)
                    .read_volatile()
            };
            cons = cons.wrapping_add(1);
            n += 1;
        }
        fence(Ordering::Release);
        self.set(IN_CONS, cons);
        if n > 0 {
            self.notify();
        }
        n
    }
    /// Put all of `buf` on the out ring, waiting (yielding) while it is full.
    fn write(&mut self, buf: &[u8]) {
        let mut done = 0;
        while done < buf.len() {
            let cons = self.get(OUT_CONS);
            let mut prod = self.get(OUT_PROD);
            fence(Ordering::Acquire);
            let mut wrote = false;
            while done < buf.len() && prod.wrapping_sub(cons) < OUT_SIZE {
                unsafe {
                    self.ring
                        .add(OUT + (prod % OUT_SIZE) as usize)
                        .write_volatile(buf[done])
                };
                prod = prod.wrapping_add(1);
                done += 1;
                wrote = true;
            }
            fence(Ordering::Release);
            self.set(OUT_PROD, prod);
            if wrote {
                self.notify();
            } else {
                std::thread::yield_now();
            }
        }
    }
}

struct ConsScheme {
    cons: Console,
    handles: BTreeMap<usize, ()>,
    next: usize,
}

impl SchemeSync for ConsScheme {
    fn scheme_root(&mut self) -> Result<usize> {
        Ok(ROOT)
    }
    fn openat(
        &mut self,
        dirfd: usize,
        _path: &str,
        _flags: usize,
        _fcntl: u32,
        ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        if dirfd != ROOT {
            return Err(Error::new(EACCES));
        }
        if ctx.uid != 0 {
            return Err(Error::new(EPERM));
        }
        let id = self.next;
        self.next += 1;
        self.handles.insert(id, ());
        Ok(OpenResult::ThisScheme {
            number: id,
            flags: NewFdFlags::empty(),
        })
    }
    fn read(
        &mut self,
        id: usize,
        buf: &mut [u8],
        _off: u64,
        flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        self.handles.get(&id).ok_or(Error::new(EBADF))?;
        match self.cons.read(buf) {
            // Non-blocking callers (getty) expect EAGAIN; EWOULDBLOCK (a different
            // number on Redox) makes ReadinessBased park a blocking read until input.
            0 if flags as usize & syscall::flag::O_NONBLOCK != 0 => Err(Error::new(EAGAIN)),
            0 => Err(Error::new(EWOULDBLOCK)),
            n => Ok(n),
        }
    }
    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        _off: u64,
        _flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        self.handles.get(&id).ok_or(Error::new(EBADF))?;
        self.cons.write(buf);
        Ok(buf.len())
    }
    fn fevent(&mut self, id: usize, _flags: EventFlags, _ctx: &CallerCtx) -> Result<EventFlags> {
        self.handles.get(&id).ok_or(Error::new(EBADF))?;
        Ok(if self.cons.input_pending() {
            EventFlags::EVENT_READ
        } else {
            EventFlags::empty()
        })
    }
    fn fsync(&mut self, _id: usize, _ctx: &CallerCtx) -> Result<()> {
        Ok(())
    }
    fn fpath(&mut self, id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        FpathWriter::with(buf, "xencons", |w| {
            w.push_str(&id.to_string());
            Ok(())
        })
    }
    fn fstat(&mut self, _id: usize, stat: &mut syscall::Stat, _ctx: &CallerCtx) -> Result<()> {
        stat.st_mode = 0o620 | MODE_CHR;
        stat.st_nlink = 1;
        Ok(())
    }
    fn on_close(&mut self, id: usize) {
        self.handles.remove(&id);
    }
}

fn main() {
    daemon::Daemon::new(run);
}

fn run(daemon: daemon::Daemon) -> ! {
    common::setup_logging(
        "xen",
        "xen-consoled",
        "xen-consoled",
        common::output_level(),
        common::file_level(),
    );
    common::init();
    let (Some(pfn), Some(port)) = (param("console-pfn"), param("console-evtchn")) else {
        log::warn!("xen-consoled: not a Xen guest, or no PV console offered");
        daemon.ready();
        std::process::exit(0);
    };
    let ring = unsafe {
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
    .expect("xen-consoled: mapping the console ring failed") as *mut u8;
    let evtchn = OpenOptions::new()
        .read(true)
        .write(true)
        .open(format!("/scheme/kernel.xen/evtchn/{port}"))
        .expect("xen-consoled: binding the console event channel failed");
    let evtchn_fd = evtchn.as_raw_fd() as usize;
    let mut probe = evtchn.try_clone().expect("xen-consoled: dup");
    let mut scheme = ConsScheme {
        cons: Console { ring, evtchn },
        handles: BTreeMap::new(),
        next: ROOT + 1,
    };

    let socket = Socket::nonblock().expect("xen-consoled: failed to create the scheme socket");
    redox_scheme::scheme::register_sync_scheme(&socket, "xencons", &mut scheme)
        .expect("xen-consoled: failed to register the xencons scheme");
    let socket_fd = socket.inner().raw();
    let mut handler = ReadinessBased::new(Box::new(socket), 16);
    scheme
        .cons
        .write(b"\r\nxen-consoled: the PV console is now served from userspace\r\n");
    log::info!("xen-consoled: serving xencons (console pfn {pfn:#x}, event channel {port})");
    daemon.ready();

    let event_queue = event::EventQueue::new().unwrap();
    event::user_data! {
        enum Ev {
            Scheme,
            Xen,
        }
    };
    event_queue
        .subscribe(socket_fd, Ev::Scheme, event::EventFlags::READ)
        .unwrap();
    event_queue
        .subscribe(evtchn_fd, Ev::Xen, event::EventFlags::READ)
        .unwrap();

    for ev in event_queue {
        let ev = ev.unwrap();
        if let Ev::Xen = ev.user_data {
            let mut b = [0u8; 8];
            let _ = probe.read(&mut b);
        }
        handler
            .read_and_process_requests(&mut scheme)
            .expect("xen-consoled: reading requests");
        handler
            .poll_all_requests(&mut scheme)
            .expect("xen-consoled: polling requests");
        handler
            .write_responses()
            .expect("xen-consoled: writing responses");
        if scheme.cons.input_pending() {
            let ids: Vec<usize> = scheme.handles.keys().copied().collect();
            for id in ids {
                let _ = handler.socket().write_response(
                    Response::post_fevent(id, EventFlags::EVENT_READ.bits()),
                    SignalBehavior::Restart,
                );
            }
        }
    }
    unreachable!()
}
