//! qubes-usb-import: one USB device from sys-usb, as a USB host controller for Redox.
//!
//! Run by qubes.USBAttach through qrexec-client-vm: stdin and stdout are the link to the
//! backend's qubes.USB service. The backend first sends "<devid> <speed>\n" (as Linux's
//! usb-export), then the link carries USB/IP (the usbip-host driver in sys-usb's kernel):
//! this end sends USBIP_CMD_SUBMIT, the backend answers USBIP_RET_SUBMIT. All header fields
//! are big-endian; control setup packets are as on the wire.
//!
//! Redox side: the same driver interface xhcid offers its class drivers (xhcid_interface),
//! as scheme usb.qubes-<backend>-<device id>, port 1: descriptors, state, request,
//! configure, attach, detach, endpoints/<n>/ctl and data (n counts the configured
//! interface's endpoints from 1, as xhcid does). The class driver for the device (usbscsid
//! for USB storage, usbhidd for HID) is started as xhcid would start it.
//!
//! Concurrent transfers across endpoints; no isochronous transfers. Usage: qubes-usb-import
//! STATEFILE BACKEND DEVICEID; the state file gets "ok <scheme>" or "error <reason>".
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex};

use redox_scheme::scheme::{register_sync_scheme, SchemeState, SchemeSync};
use redox_scheme::{CallerCtx, Id, OpenResult, RequestKind, Response, SignalBehavior, Socket};
use scheme_utils::FpathWriter;
use smallvec::SmallVec;
use syscall::schemev2::NewFdFlags;
use syscall::{
    Error, Result, Stat, EAGAIN, EBADF, EBUSY, ECANCELED, EINVAL, EIO, ENODEV, ENOENT, ENOSYS,
    EOPNOTSUPP, MODE_DIR, MODE_FILE,
};
use xhcid_interface::{
    validate_raw_port_req, ConfDesc, ConfigureEndpointsReq, DevDesc, EndpDesc, EndpDirection,
    EndpointStatus, IfDesc, PortReq, PortReqDirection, PortReqRecipient, PortReqTy,
    PortTransferStatus, PortTransferStatusKind, SuperSpeedCmp, UnknownDesc, XhciEndpCtlDirection,
    XhciEndpCtlReq, XhciEndpCtlRes, ENV_XHCID_ALTERNATE_SETTING, ENV_XHCID_CONFIG_VALUE,
    ENV_XHCID_INTERFACE_NUM,
};

/// Where the USB class drivers started here write their output: the logging scheme, next to
/// this program's own log.
const DRIVER_LOG: &str = "/scheme/logging/xen/qubes-usb-import/class-drivers.log";

fn log(msg: &str) {
    log::info!("qubes-usb-import: {msg}");
}

/// Text that came from the device or the backend, for logs and the state file: control
/// characters (newlines, escape sequences) become '?'.
fn shown(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

const CMD_SUBMIT: u32 = 1;
const CMD_UNLINK: u32 = 2;
const RET_SUBMIT: u32 = 3;
const RET_UNLINK: u32 = 4;
const EPIPE: i32 = -32;
#[cfg(test)]
const ECONNRESET: i32 = -104;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UsbSpeed {
    Low,
    Full,
    High,
    Super,
    SuperPlus,
}

impl UsbSpeed {
    fn parse(raw: &str) -> std::result::Result<Self, String> {
        let trimmed = raw.trim();
        match trimmed {
            "1.5" => Ok(Self::Low),
            "12" => Ok(Self::Full),
            "480" | "53.3-480" => Ok(Self::High),
            "5000" => Ok(Self::Super),
            "10000" | "20000" => Ok(Self::SuperPlus),
            _ => {
                if let Ok(mbps) = trimmed.parse::<u32>() {
                    if mbps >= 10_000 {
                        return Ok(Self::SuperPlus);
                    }
                    if mbps >= 5_000 {
                        return Ok(Self::Super);
                    }
                }
                Err(format!("unsupported USB speed {:?}", shown(trimmed)))
            }
        }
    }
}

fn usbip_interrupt_interval(speed: UsbSpeed, b_interval: u8) -> u32 {
    match speed {
        UsbSpeed::Low | UsbSpeed::Full => u32::from(b_interval.max(1)),
        UsbSpeed::High | UsbSpeed::Super | UsbSpeed::SuperPlus => {
            1u32 << (b_interval.clamp(1, 16) - 1)
        }
    }
}

#[derive(Default)]
struct UrbCancelState {
    cancelled: bool,
    target: Option<(u32, u64)>,
    unlink_sent: bool,
    on_cancel: Option<Arc<dyn Fn() + Send + Sync>>,
}

#[derive(Default)]
struct UrbCancelHandle {
    state: Mutex<UrbCancelState>,
}

impl UrbCancelHandle {
    fn new() -> Self {
        Self::default()
    }

    fn is_cancelled(&self) -> bool {
        self.state.lock().unwrap().cancelled
    }

    fn set_on_cancel(&self, cb: Option<Arc<dyn Fn() + Send + Sync>>) {
        self.state.lock().unwrap().on_cancel = cb;
    }

    fn begin_cancel(&self) -> (Option<(u32, u64)>, Option<Arc<dyn Fn() + Send + Sync>>) {
        let mut st = self.state.lock().unwrap();
        st.cancelled = true;
        let cb = st.on_cancel.clone();
        let target = match st.target {
            Some(target) if !st.unlink_sent => {
                st.unlink_sent = true;
                Some(target)
            }
            _ => None,
        };
        (target, cb)
    }
}

struct ActiveCancelRegistry<K: Ord + Copy = Id> {
    entries: Mutex<BTreeMap<K, Arc<UrbCancelHandle>>>,
}

impl<K: Ord + Copy> Default for ActiveCancelRegistry<K> {
    fn default() -> Self {
        Self {
            entries: Mutex::new(BTreeMap::new()),
        }
    }
}

impl<K: Ord + Copy> ActiveCancelRegistry<K> {
    fn register(&self, id: K) -> Arc<UrbCancelHandle> {
        let handle = Arc::new(UrbCancelHandle::new());
        self.entries
            .lock()
            .unwrap()
            .insert(id, Arc::clone(&handle));
        handle
    }

    fn lookup(&self, id: K) -> Option<Arc<UrbCancelHandle>> {
        self.entries.lock().unwrap().get(&id).cloned()
    }

    fn remove_if_same(&self, id: K, handle: &Arc<UrbCancelHandle>) -> bool {
        let mut map = self.entries.lock().unwrap();
        if map
            .get(&id)
            .map_or(false, |cur| Arc::ptr_eq(cur, handle))
        {
            map.remove(&id);
            true
        } else {
            false
        }
    }
}

const MAX_PENDING_UNLINKS: usize = 256;
const MAX_UNLINKED_LATE: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LateStallTag {
    ep: u8,
    config_epoch: u64,
    reset_epoch: u64,
}

#[derive(Clone, Copy)]
struct LateUnlinkedUrb {
    dir_in: bool,
    req_len: usize,
    late_stall: Option<LateStallTag>,
}

enum PendingReply {
    Submit(Reply),
    Unlinked(i32),
}

#[derive(Debug)]
enum SubmitError {
    Cancelled(Option<i32>),
    Io(io::Error),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PendingUnlink {
    target_seq: u32,
    target_submit_id: u64,
}

struct PendingUrb {
    submit_id: u64,
    dir_in: bool,
    req_len: usize,
    late_stall: Option<LateStallTag>,
    tx: Sender<io::Result<PendingReply>>,
}

struct InFlightUrbs {
    pending: BTreeMap<u32, PendingUrb>,
    pending_unlinks: BTreeMap<u32, PendingUnlink>,
    unlinked_late: BTreeMap<u32, LateUnlinkedUrb>,
    next_submit_id: u64,
    dead_reason: Option<String>,
    on_dead: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    on_late_stall: Option<Arc<dyn Fn(LateStallTag) + Send + Sync>>,
}

impl Default for InFlightUrbs {
    fn default() -> Self {
        Self {
            pending: BTreeMap::new(),
            pending_unlinks: BTreeMap::new(),
            unlinked_late: BTreeMap::new(),
            next_submit_id: 0,
            dead_reason: None,
            on_dead: None,
            on_late_stall: None,
        }
    }
}

impl InFlightUrbs {
    fn seq_in_use(&self, seq: u32) -> bool {
        self.pending.contains_key(&seq)
            || self.pending_unlinks.contains_key(&seq)
            || self.unlinked_late.contains_key(&seq)
            || self.pending_unlinks.values().any(|u| u.target_seq == seq)
    }

    fn record_unlinked_late(
        &mut self,
        seq: u32,
        entry: LateUnlinkedUrb,
    ) -> std::result::Result<(), String> {
        if self.unlinked_late.contains_key(&seq) {
            return Err(format!(
                "duplicate unresolved zero-status USB/IP unlink seq {seq}; terminating link"
            ));
        }
        if self.unlinked_late.len() >= MAX_UNLINKED_LATE {
            return Err(format!(
                "too many unresolved zero-status USB/IP unlinks ({} pending); terminating link",
                self.unlinked_late.len()
            ));
        }
        self.unlinked_late.insert(seq, entry);
        Ok(())
    }

    fn fail_all(&mut self, why: String) -> (Option<Arc<dyn Fn(&str) + Send + Sync>>, String) {
        let reason = match self.dead_reason {
            Some(ref existing) => existing.clone(),
            None => {
                self.dead_reason = Some(why.clone());
                why
            }
        };
        let entries = std::mem::take(&mut self.pending);
        self.pending_unlinks.clear();
        self.unlinked_late.clear();
        self.on_late_stall = None;
        for (_, entry) in entries {
            let _ = entry.tx.send(Err(io::Error::other(reason.clone())));
        }
        (self.on_dead.take(), reason)
    }
}

fn fail_all_and_notify(in_flight: &Mutex<InFlightUrbs>, why: String) {
    let (cb, reason) = in_flight.lock().unwrap().fail_all(why);
    if let Some(cb) = cb {
        cb(&reason);
    }
}

struct LinkWriter<W: Write> {
    w: W,
    next_seq: u32,
    dead: bool,
}

/// The USB/IP link to the backend, supporting concurrent multiplexed URBs.
///
/// Lock order: `writer` -> `in_flight` (never reversed; reader acquires only `in_flight`).
struct Link<W: Write = File> {
    writer: Mutex<LinkWriter<W>>,
    devid: u32,
    speed: UsbSpeed,
    in_flight: Arc<Mutex<InFlightUrbs>>,
}

struct Reply {
    seq: u32,
    status: i32,
    actual: usize,
    data: Vec<u8>,
}

trait DriverProcess {
    fn stop(&mut self);
}

impl DriverProcess for Child {
    fn stop(&mut self) {
        let _ = self.kill();
        let _ = self.wait();
    }
}

enum LifecyclePhase {
    Starting,
    Ready,
    Terminating { reason: String, was_ready: bool },
}

struct LifecycleState<C> {
    phase: LifecyclePhase,
    drivers: Vec<C>,
    spawning: usize,
    teardown_done: bool,
}

/// Coordinates startup driver registration, readiness publication, and terminal teardown.
///
/// Lock order: `lifecycle.state` -> `in_flight` (never reversed; `fail_all_and_notify` and
/// `Link::submit` release `in_flight` and `writer` before invoking the detach callback).
struct ImporterLifecycle<C: DriverProcess> {
    state: Mutex<LifecycleState<C>>,
    cv: Condvar,
    in_flight: Arc<Mutex<InFlightUrbs>>,
    state_path: String,
}

struct SpawnPermit<'a, C: DriverProcess> {
    lifecycle: &'a ImporterLifecycle<C>,
    active: bool,
}

impl<C: DriverProcess> ImporterLifecycle<C> {
    fn new(in_flight: Arc<Mutex<InFlightUrbs>>, state_path: String) -> Self {
        Self {
            state: Mutex::new(LifecycleState {
                phase: LifecyclePhase::Starting,
                drivers: Vec::new(),
                spawning: 0,
                teardown_done: false,
            }),
            cv: Condvar::new(),
            in_flight,
            state_path,
        }
    }

    fn begin_driver_spawn(&self) -> std::result::Result<SpawnPermit<'_, C>, String> {
        let mut st = self.state.lock().unwrap();
        match &st.phase {
            LifecyclePhase::Starting => {
                if let Some(ref why) = self.in_flight.lock().unwrap().dead_reason {
                    return Err(why.clone());
                }
                st.spawning += 1;
                Ok(SpawnPermit {
                    lifecycle: self,
                    active: true,
                })
            }
            LifecyclePhase::Terminating { reason, .. } => Err(reason.clone()),
            LifecyclePhase::Ready => {
                Err("driver spawn attempted after startup completed".to_string())
            }
        }
    }

    fn publish_ready_with<F>(&self, write_ok: F) -> std::result::Result<(), String>
    where
        F: FnOnce() -> io::Result<()>,
    {
        let mut st = self.state.lock().unwrap();
        match &st.phase {
            LifecyclePhase::Terminating { reason, .. } => Err(reason.clone()),
            LifecyclePhase::Ready => Ok(()),
            LifecyclePhase::Starting => {
                // Retain `in_flight` across `write_ok()` and the `Ready` transition
                // (lock order: `lifecycle.state -> in_flight`) so concurrent link failure
                // cannot record `dead_reason` while readiness is being published.
                let inf = self.in_flight.lock().unwrap();
                if let Some(ref why) = inf.dead_reason {
                    return Err(why.clone());
                }
                if let Err(e) = write_ok() {
                    return Err(format!("writing readiness state: {e}"));
                }
                st.phase = LifecyclePhase::Ready;
                drop(inf);
                Ok(())
            }
        }
    }

    fn publish_ready(&self, summary: &str) -> std::result::Result<(), String> {
        self.publish_ready_with(|| {
            log(summary);
            write_state_file_atomic(Path::new(&self.state_path), &format!("ok {summary}\n"))
        })
    }

    fn terminate_with<F>(&self, why: &str, write_error_state: F) -> (bool, i32)
    where
        F: FnOnce(&str),
    {
        let mut st = self.state.lock().unwrap();
        match &st.phase {
            LifecyclePhase::Starting => {
                st.phase = LifecyclePhase::Terminating {
                    reason: why.to_string(),
                    was_ready: false,
                };
            }
            LifecyclePhase::Ready => {
                st.phase = LifecyclePhase::Terminating {
                    reason: why.to_string(),
                    was_ready: true,
                };
            }
            LifecyclePhase::Terminating { was_ready, .. } => {
                let exit_code = if *was_ready { 0 } else { 1 };
                while !st.teardown_done {
                    st = self.cv.wait(st).unwrap();
                }
                return (false, exit_code);
            }
        }

        loop {
            let batch = std::mem::take(&mut st.drivers);
            if !batch.is_empty() {
                drop(st);
                for mut c in batch {
                    c.stop();
                }
                st = self.state.lock().unwrap();
                continue;
            }
            if st.spawning > 0 {
                st = self.cv.wait(st).unwrap();
                continue;
            }
            break;
        }

        let (reason, was_ready) = match &st.phase {
            LifecyclePhase::Terminating { reason, was_ready } => (reason.clone(), *was_ready),
            _ => unreachable!(),
        };
        if was_ready {
            log(&format!(
                "the link to the backend ended ({reason}): device detached"
            ));
        } else {
            log(&reason);
            write_error_state(&reason);
        }
        st.teardown_done = true;
        self.cv.notify_all();
        (true, if was_ready { 0 } else { 1 })
    }

    /// Stops started drivers cleanly on teardown or startup failure and exits.
    fn terminate_and_exit(&self, why: &str) -> ! {
        let (_, code) = self.terminate_with(why, |msg| {
            let _ = write_state_file_atomic(
                Path::new(&self.state_path),
                &format!("error {msg}\n"),
            );
        });
        std::process::exit(code);
    }
}

impl<C: DriverProcess> SpawnPermit<'_, C> {
    fn register(mut self, mut child: C) -> std::result::Result<(), String> {
        let failure = {
            let mut st = self.lifecycle.state.lock().unwrap();
            match &st.phase {
                LifecyclePhase::Starting => {
                    match self.lifecycle.in_flight.lock().unwrap().dead_reason.clone() {
                        None => {
                            st.drivers.push(child);
                            st.spawning = st.spawning.saturating_sub(1);
                            self.active = false;
                            if st.spawning == 0 {
                                self.lifecycle.cv.notify_all();
                            }
                            return Ok(());
                        }
                        Some(why) => why,
                    }
                }
                LifecyclePhase::Terminating { reason, .. } => reason.clone(),
                LifecyclePhase::Ready => {
                    "driver registration attempted after startup completed".to_string()
                }
            }
        };
        // Keep `self.active == true` (`spawning > 0`) while stopping so teardown waits here.
        child.stop();
        Err(failure)
    }
}

impl<C: DriverProcess> Drop for SpawnPermit<'_, C> {
    fn drop(&mut self) {
        if self.active {
            let mut st = self.lifecycle.state.lock().unwrap();
            st.spawning = st.spawning.saturating_sub(1);
            if st.spawning == 0 {
                self.lifecycle.cv.notify_all();
            }
        }
    }
}

enum ReadReplyOutcome {
    Submit(Reply, Sender<io::Result<PendingReply>>),
    UnlinkHandled,
}

fn read_usbip_reply<R: Read>(
    r: &mut R,
    in_flight: &Mutex<InFlightUrbs>,
) -> std::result::Result<ReadReplyOutcome, String> {
    let mut untrusted_hdr = [0u8; 48];
    r.read_exact(&mut untrusted_hdr).map_err(|e| e.to_string())?;
    let f = |i: usize| u32::from_be_bytes(untrusted_hdr[i * 4..i * 4 + 4].try_into().unwrap());
    let untrusted_cmd = f(0);
    let untrusted_seq = f(1);
    if untrusted_cmd == RET_UNLINK {
        let untrusted_status = f(5) as i32;
        let maybe_waiter = {
            let mut inf = in_flight.lock().unwrap();
            if let Some(ref why) = inf.dead_reason {
                return Err(why.clone());
            }
            let Some(&unlink) = inf.pending_unlinks.get(&untrusted_seq) else {
                return Err(format!(
                    "unrequested reply command {} seq {}",
                    untrusted_cmd, untrusted_seq
                ));
            };
            // Linux usbip stub_complete() frees the unlinked URB and sends RET_UNLINK
            // without RET_SUBMIT regardless of urb->status (0, -ECONNRESET, or -EPIPE).
            // Always wake the matching submitter here; check submit_id so a delayed
            // RET_UNLINK after sequence wraparound can never cancel a newer URB. When
            // status == 0, remember metadata up to MAX_UNLINKED_LATE so a reordered late
            // RET_SUBMIT can still be framed, drained, and surface a terminal stall to its
            // epoch; saturating MAX_UNLINKED_LATE terminates the link instead of evicting
            // an active sequence reservation.
            let matched = inf
                .pending
                .get(&unlink.target_seq)
                .map_or(false, |p| p.submit_id == unlink.target_submit_id);
            let waiter = if matched {
                if untrusted_status == 0 {
                    if let Some(pending) = inf.pending.get(&unlink.target_seq) {
                        let late = LateUnlinkedUrb {
                            dir_in: pending.dir_in,
                            req_len: pending.req_len,
                            late_stall: pending.late_stall,
                        };
                        inf.record_unlinked_late(unlink.target_seq, late)?;
                    }
                }
                inf.pending
                    .remove(&unlink.target_seq)
                    .map(|pending| pending.tx)
            } else {
                None
            };
            inf.pending_unlinks.remove(&untrusted_seq);
            waiter
        };
        if let Some(tx) = maybe_waiter {
            let _ = tx.send(Ok(PendingReply::Unlinked(untrusted_status)));
        }
        return Ok(ReadReplyOutcome::UnlinkHandled);
    }
    if untrusted_cmd != RET_SUBMIT {
        return Err(format!(
            "unexpected reply command {} seq {}",
            untrusted_cmd, untrusted_seq
        ));
    }
    // Look up request metadata without removing the pending entry yet so any concurrent writer
    // failure calling `fail_all` while payload `read_exact` blocks still wakes this caller.
    let (dir_in, req_len, is_late_unlinked) = {
        let inf = in_flight.lock().unwrap();
        if let Some(ref why) = inf.dead_reason {
            return Err(why.clone());
        }
        if let Some(pending) = inf.pending.get(&untrusted_seq) {
            (pending.dir_in, pending.req_len, false)
        } else if let Some(&entry) = inf.unlinked_late.get(&untrusted_seq) {
            (entry.dir_in, entry.req_len, true)
        } else {
            return Err(format!(
                "unrequested reply command {} seq {}",
                untrusted_cmd, untrusted_seq
            ));
        }
    };
    let untrusted_packets = f(8);
    if untrusted_packets != 0 && untrusted_packets != u32::MAX {
        // Isochronous descriptors: this end never submits an isochronous transfer, so a
        // reply that carries any is a protocol violation. Don't size a buffer from the
        // backend's count (up to 64 GiB); end the link as for any other bad reply.
        return Err(format!(
            "reply {untrusted_seq} carries {untrusted_packets} isochronous descriptors, none asked for"
        ));
    }
    let untrusted_actual = f(6);
    let actual = match usize::try_from(untrusted_actual)
        .ok()
        .filter(|&n| n <= req_len)
    {
        Some(n) => n,
        None => {
            return Err(format!(
                "reply {untrusted_seq} overrun: actual_length {untrusted_actual} exceeds requested {req_len}"
            ));
        }
    };
    let untrusted_status = f(5) as i32;
    let mut data = Vec::new();
    if dir_in && actual > 0 {
        data = vec![0u8; actual];
        r.read_exact(&mut data).map_err(|e| e.to_string())?;
    }
    if is_late_unlinked {
        let (on_late_stall, late_stall) = {
            let mut inf = in_flight.lock().unwrap();
            if let Some(ref why) = inf.dead_reason {
                return Err(why.clone());
            }
            let Some(entry) = inf.unlinked_late.remove(&untrusted_seq) else {
                return Err(format!(
                    "unrequested reply command {} seq {}",
                    untrusted_cmd, untrusted_seq
                ));
            };
            let cb = if untrusted_status == EPIPE {
                inf.on_late_stall.clone()
            } else {
                None
            };
            (cb, entry.late_stall)
        };
        if let (Some(cb), Some(tag)) = (on_late_stall, late_stall) {
            cb(tag);
        }
        return Ok(ReadReplyOutcome::UnlinkHandled);
    }
    let pending = {
        let mut inf = in_flight.lock().unwrap();
        if let Some(ref why) = inf.dead_reason {
            return Err(why.clone());
        }
        match inf.pending.remove(&untrusted_seq) {
            Some(pending) => pending,
            None => {
                return Err(format!(
                    "unrequested reply command {} seq {}",
                    untrusted_cmd, untrusted_seq
                ));
            }
        }
    };
    Ok(ReadReplyOutcome::Submit(
        Reply {
            seq: untrusted_seq,
            status: untrusted_status,
            actual,
            data,
        },
        pending.tx,
    ))
}

fn reader_loop<R: Read>(
    mut r: R,
    in_flight: Arc<Mutex<InFlightUrbs>>,
) -> std::result::Result<(), String> {
    loop {
        match read_usbip_reply(&mut r, &in_flight) {
            Ok(ReadReplyOutcome::Submit(reply, tx)) => {
                let _ = tx.send(Ok(PendingReply::Submit(reply)));
            }
            Ok(ReadReplyOutcome::UnlinkHandled) => {}
            Err(why) => {
                fail_all_and_notify(&in_flight, why.clone());
                return Err(why);
            }
        }
    }
}

/// Reads USBIP_RET_SUBMIT replies; the only reader of the link.
fn reader(r: File, in_flight: Arc<Mutex<InFlightUrbs>>, lifecycle: Arc<ImporterLifecycle<Child>>) {
    if let Err(why) = reader_loop(r, in_flight) {
        lifecycle.terminate_and_exit(&why);
    }
}

fn encode_usbip_submit(
    seq: u32,
    devid: u32,
    ep: u8,
    dir_in: bool,
    setup: [u8; 8],
    out: &[u8],
    in_len: usize,
    interval: u32,
) -> io::Result<(Vec<u8>, usize)> {
    let req_len = if dir_in { in_len } else { out.len() };
    let len =
        u32::try_from(req_len).map_err(|_| io::Error::other("transfer length exceeds u32::MAX"))?;
    let mut h = Vec::with_capacity(48 + out.len());
    for v in [
        CMD_SUBMIT,
        seq,
        devid,
        dir_in as u32,
        u32::from(ep & 0x7f),
        0,
        len,
        0,
        0,
        interval,
    ] {
        h.extend_from_slice(&v.to_be_bytes());
    }
    h.extend_from_slice(&setup);
    if !dir_in {
        h.extend_from_slice(out);
    }
    Ok((h, req_len))
}

fn encode_usbip_unlink(seq: u32, devid: u32, unlink_seqnum: u32) -> [u8; 48] {
    let mut frame = [0u8; 48];
    for (idx, word) in [CMD_UNLINK, seq, devid, 0, 0, unlink_seqnum]
        .iter()
        .enumerate()
    {
        frame[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    frame
}

struct Urb {
    status: i32,
    data: Vec<u8>,
    actual: usize,
}

impl<W: Write> Link<W> {
    fn new(w: W, devid: u32, speed: UsbSpeed, in_flight: Arc<Mutex<InFlightUrbs>>) -> Self {
        Self {
            writer: Mutex::new(LinkWriter {
                w,
                next_seq: 0,
                dead: false,
            }),
            devid,
            speed,
            in_flight,
        }
    }

    fn speed(&self) -> UsbSpeed {
        self.speed
    }

    fn arm_detach_on_failure(&self, cb: Arc<dyn Fn(&str) + Send + Sync>) {
        let fire_now = {
            let mut inf = self.in_flight.lock().unwrap();
            if let Some(ref why) = inf.dead_reason {
                Some((cb, why.clone()))
            } else {
                inf.on_dead = Some(cb);
                None
            }
        };
        if let Some((cb, why)) = fire_now {
            cb(&why);
        }
    }

    fn set_on_late_stall(&self, cb: Arc<dyn Fn(LateStallTag) + Send + Sync>) {
        self.in_flight.lock().unwrap().on_late_stall = Some(cb);
    }

    fn send_unlink_locked(
        writer: &mut LinkWriter<W>,
        in_flight: &Mutex<InFlightUrbs>,
        devid: u32,
        target_seq: u32,
        target_submit_id: u64,
    ) -> std::result::Result<(), (io::Error, Option<Arc<dyn Fn(&str) + Send + Sync>>, String)> {
        let mut unlink_seq = writer.next_seq.wrapping_add(1);
        if unlink_seq == 0 {
            unlink_seq = 1;
        }
        {
            let mut inf = in_flight.lock().unwrap();
            if let Some(ref why) = inf.dead_reason {
                return Err((io::Error::other(why.clone()), None, String::new()));
            }
            let matched = inf
                .pending
                .get(&target_seq)
                .map_or(false, |p| p.submit_id == target_submit_id);
            if !matched {
                return Ok(());
            }
            if inf.pending_unlinks.len() >= MAX_PENDING_UNLINKS {
                let why = format!(
                    "too many unacknowledged USB/IP unlinks ({} pending); terminating link",
                    inf.pending_unlinks.len()
                );
                writer.dead = true;
                let (cb, reason) = inf.fail_all(why.clone());
                return Err((io::Error::other(why), cb, reason));
            }
            while inf.seq_in_use(unlink_seq) {
                unlink_seq = unlink_seq.wrapping_add(1);
                if unlink_seq == 0 {
                    unlink_seq = 1;
                }
            }
            inf.pending_unlinks.insert(
                unlink_seq,
                PendingUnlink {
                    target_seq,
                    target_submit_id,
                },
            );
            writer.next_seq = unlink_seq;
        }
        let frame = encode_usbip_unlink(unlink_seq, devid, target_seq);
        if let Err(e) = writer.w.write_all(&frame).and_then(|()| writer.w.flush()) {
            writer.dead = true;
            let (cb, reason) = in_flight.lock().unwrap().fail_all(e.to_string());
            return Err((e, cb, reason));
        }
        Ok(())
    }

    fn send_unlink_for_target(&self, target_seq: u32, target_submit_id: u64) {
        let unlink_res = {
            let mut writer = self.writer.lock().unwrap();
            if writer.dead {
                return;
            }
            Self::send_unlink_locked(
                &mut writer,
                &self.in_flight,
                self.devid,
                target_seq,
                target_submit_id,
            )
        };
        if let Err((_, Some(cb), reason)) = unlink_res {
            cb(&reason);
        }
    }

    fn cancel_urb(&self, cancel: &Arc<UrbCancelHandle>) {
        let (target, on_cancel) = cancel.begin_cancel();
        if let Some(cb) = on_cancel {
            cb();
        }
        let Some((target_seq, target_submit_id)) = target else {
            return;
        };
        self.send_unlink_for_target(target_seq, target_submit_id);
    }

    #[cfg(test)]
    fn submit(
        &self,
        ep: u8,
        dir_in: bool,
        setup: [u8; 8],
        out: &[u8],
        in_len: usize,
        interval: u32,
    ) -> io::Result<Urb> {
        self.submit_cancellable(ep, dir_in, setup, out, in_len, interval, None, None)
            .map_err(|err| match err {
                SubmitError::Cancelled(_) => io::Error::other("request cancelled"),
                SubmitError::Io(e) => e,
            })
    }

    fn submit_cancellable(
        &self,
        ep: u8,
        dir_in: bool,
        setup: [u8; 8],
        out: &[u8],
        in_len: usize,
        interval: u32,
        cancel: Option<&Arc<UrbCancelHandle>>,
        late_stall: Option<LateStallTag>,
    ) -> std::result::Result<Urb, SubmitError> {
        struct CancelSeqGuard<'a> {
            cancel: Option<&'a Arc<UrbCancelHandle>>,
            target: (u32, u64),
        }
        impl Drop for CancelSeqGuard<'_> {
            fn drop(&mut self) {
                if let Some(c) = self.cancel {
                    if let Ok(mut st) = c.state.lock() {
                        if st.target == Some(self.target) {
                            st.target = None;
                            st.unlink_sent = false;
                        }
                    }
                }
            }
        }

        let (seq, submit_id, req_len, rx) = {
            let mut writer = self.writer.lock().unwrap();
            if writer.dead {
                return Err(SubmitError::Io(io::Error::other(
                    "the link to the backend is gone",
                )));
            }
            if let Some(c) = cancel {
                if c.state.lock().unwrap().cancelled {
                    return Err(SubmitError::Cancelled(None));
                }
            }
            let mut next = writer.next_seq.wrapping_add(1);
            if next == 0 {
                next = 1;
            }
            let (frame, req_len) =
                encode_usbip_submit(next, self.devid, ep, dir_in, setup, out, in_len, interval)
                    .map_err(SubmitError::Io)?;
            let (tx, rx) = channel();
            let submit_id = {
                let mut inf = self.in_flight.lock().unwrap();
                if let Some(ref why) = inf.dead_reason {
                    return Err(SubmitError::Io(io::Error::other(why.clone())));
                }
                while inf.seq_in_use(next) {
                    next = next.wrapping_add(1);
                    if next == 0 {
                        next = 1;
                    }
                }
                // Re-encode only if seq collision forced advancing `next` (virtually never with u32).
                let frame = if next.to_be_bytes() != frame[4..8] {
                    encode_usbip_submit(next, self.devid, ep, dir_in, setup, out, in_len, interval)
                        .map_err(SubmitError::Io)?
                        .0
                } else {
                    frame
                };
                let mut submit_id = inf.next_submit_id.wrapping_add(1);
                if submit_id == 0 {
                    submit_id = 1;
                }
                inf.next_submit_id = submit_id;
                inf.pending.insert(
                    next,
                    PendingUrb {
                        submit_id,
                        dir_in,
                        req_len,
                        late_stall,
                        tx,
                    },
                );
                writer.next_seq = next;
                drop(inf);
                if let Err(e) = writer.w.write_all(&frame).and_then(|()| writer.w.flush()) {
                    writer.dead = true;
                    let (cb, reason) = self.in_flight.lock().unwrap().fail_all(e.to_string());
                    drop(writer);
                    if let Some(cb) = cb {
                        cb(&reason);
                    }
                    return Err(SubmitError::Io(e));
                }
                submit_id
            };
            if let Some(c) = cancel {
                let send_unlink_now = {
                    let mut st = c.state.lock().unwrap();
                    st.target = Some((next, submit_id));
                    if st.cancelled && !st.unlink_sent {
                        st.unlink_sent = true;
                        true
                    } else {
                        false
                    }
                };
                if send_unlink_now {
                    let unlink_res = Self::send_unlink_locked(
                        &mut writer,
                        &self.in_flight,
                        self.devid,
                        next,
                        submit_id,
                    );
                    if let Err((e, cb, reason)) = unlink_res {
                        drop(writer);
                        if let Some(cb) = cb {
                            cb(&reason);
                        }
                        return Err(SubmitError::Io(e));
                    }
                }
            }
            (next, submit_id, req_len, rx)
        };
        let _seq_guard = CancelSeqGuard {
            cancel,
            target: (seq, submit_id),
        };

        let reply = match rx.recv() {
            Ok(Ok(PendingReply::Submit(r))) => r,
            Ok(Ok(PendingReply::Unlinked(status))) => return Err(SubmitError::Cancelled(Some(status))),
            Ok(Err(e)) => return Err(SubmitError::Io(e)),
            Err(_) => {
                let why = "the link to the backend is gone".to_string();
                fail_all_and_notify(&self.in_flight, why.clone());
                return Err(SubmitError::Io(io::Error::other(why)));
            }
        };

        if reply.seq != seq
            || reply.actual > req_len
            || (dir_in && reply.data.len() != reply.actual)
            || (!dir_in && !reply.data.is_empty())
        {
            let why = format!(
                "malformed reply for {} (expected {}): actual {} data_len {} (requested {} dir_in={})",
                reply.seq,
                seq,
                reply.actual,
                reply.data.len(),
                req_len,
                dir_in
            );
            fail_all_and_notify(&self.in_flight, why.clone());
            return Err(SubmitError::Io(io::Error::other(why)));
        }

        let (status, actual, data) = (reply.status, reply.actual, reply.data);
        if status != 0 && status != EPIPE {
            let shown_bytes: Vec<u8> = if dir_in {
                data.iter().take(16).copied().collect()
            } else {
                out.iter().take(16).copied().collect()
            };
            log(&format!(
                "urb {} ep {:#x} {} len {} setup {:02x?} -> status {} actual {} {:02x?}",
                seq,
                ep,
                if dir_in { "in" } else { "out" },
                req_len,
                setup,
                status,
                actual,
                shown_bytes
            ));
        }
        Ok(Urb {
            status,
            data,
            actual,
        })
    }

    /// A control transfer on endpoint 0.
    fn control(
        &self,
        req_type: u8,
        request: u8,
        value: u16,
        index: u16,
        out: &[u8],
        in_len: usize,
    ) -> io::Result<Urb> {
        self.control_cancellable(req_type, request, value, index, out, in_len, None)
            .map_err(|err| match err {
                SubmitError::Cancelled(_) => io::Error::other("request cancelled"),
                SubmitError::Io(e) => e,
            })
    }

    fn control_cancellable(
        &self,
        req_type: u8,
        request: u8,
        value: u16,
        index: u16,
        out: &[u8],
        in_len: usize,
        cancel: Option<&Arc<UrbCancelHandle>>,
    ) -> std::result::Result<Urb, SubmitError> {
        let dir_in = req_type & 0x80 != 0;
        let length = u16::try_from(if dir_in { in_len } else { out.len() })
            .map_err(|_| SubmitError::Io(io::Error::other("control transfer length exceeds u16::MAX")))?;
        let mut setup = [0u8; 8];
        setup[0] = req_type;
        setup[1] = request;
        setup[2..4].copy_from_slice(&value.to_le_bytes());
        setup[4..6].copy_from_slice(&index.to_le_bytes());
        setup[6..8].copy_from_slice(&length.to_le_bytes());
        self.submit_cancellable(0, dir_in, setup, out, in_len, 0, cancel, None)
    }

    fn get_descriptor(&self, kind: u8, idx: u8, lang: u16, len: usize) -> io::Result<Vec<u8>> {
        let u = self.control(
            0x80,
            6,
            u16::from(kind) << 8 | u16::from(idx),
            lang,
            &[],
            len,
        )?;
        if u.status != 0 {
            return Err(io::Error::other(format!(
                "GET_DESCRIPTOR {kind}/{idx}: status {}",
                u.status
            )));
        }
        Ok(u.data)
    }

    fn get_optional_descriptor(
        &self,
        kind: u8,
        idx: u8,
        lang: u16,
        len: usize,
    ) -> io::Result<Option<Vec<u8>>> {
        let u = self.control(
            0x80,
            6,
            u16::from(kind) << 8 | u16::from(idx),
            lang,
            &[],
            len,
        )?;
        if u.status != 0 {
            return Ok(None);
        }
        Ok(Some(u.data))
    }

    fn string(&self, idx: u8, lang: u16) -> io::Result<Option<String>> {
        if idx == 0 {
            return Ok(None);
        }
        let Some(d) = self.get_optional_descriptor(3, idx, lang, 255)? else {
            return Ok(None);
        };
        let Some(bytes) = d.get(2..) else {
            return Ok(None);
        };
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        Ok(Some(shown(&String::from_utf16_lossy(&units))))
    }
}

fn le16(d: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([d[i], d[i + 1]])
}

fn parse_config_descriptor_bytes(all: &[u8]) -> io::Result<ConfDesc> {
    if all.len() < 9 || all[1] != 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short or malformed configuration descriptor",
        ));
    }
    let header_len = usize::from(all[0]);
    if header_len < 9 || header_len > all.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid configuration descriptor header length",
        ));
    }
    let declared_total = usize::from(le16(all, 2));
    if declared_total < header_len || all.len() < declared_total {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated configuration descriptor payload",
        ));
    }
    let configuration_value = all[5];
    if configuration_value == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "configuration descriptor has bConfigurationValue 0",
        ));
    }
    let expected_num_interfaces = all[4];
    let stream = &all[..declared_total];

    let mut interface_descs: SmallVec<[IfDesc; 1]> = SmallVec::new();
    let mut unknown_descs = SmallVec::new();
    let mut iface_alts: BTreeMap<u8, BTreeSet<u8>> = BTreeMap::new();
    let mut cur_declared_eps: Option<u8> = None;
    let mut cur_iface_seen_dcis: BTreeSet<u8> = BTreeSet::new();
    let mut can_attach_ssc = false;

    let finalize_iface =
        |ifaces: &SmallVec<[IfDesc; 1]>, declared_eps: &mut Option<u8>| -> io::Result<()> {
            if let Some(expected_eps) = declared_eps.take() {
                let Some(iface) = ifaces.last() else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "internal configuration parser error",
                    ));
                };
                if iface.endpoints.len() != usize::from(expected_eps) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "interface {} alt {} declared {} endpoint(s) but descriptor stream contained {}",
                            iface.number,
                            iface.alternate_setting,
                            expected_eps,
                            iface.endpoints.len()
                        ),
                    ));
                }
            }
            Ok(())
        };

    let mut i = header_len;
    while i < stream.len() {
        if i + 2 > stream.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated descriptor header inside configuration",
            ));
        }
        let len = usize::from(stream[i]);
        if len < 2 || i + len > stream.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid descriptor length inside configuration",
            ));
        }
        let x = &stream[i..i + len];
        match x[1] {
            4 => {
                if len < 9 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "truncated interface descriptor",
                    ));
                }
                finalize_iface(&interface_descs, &mut cur_declared_eps)?;
                if !iface_alts.entry(x[2]).or_default().insert(x[3]) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("duplicate interface {} alternate {}", x[2], x[3]),
                    ));
                }
                cur_iface_seen_dcis.clear();
                cur_declared_eps = Some(x[4]);
                can_attach_ssc = false;
                interface_descs.push(IfDesc {
                    kind: 4,
                    number: x[2],
                    alternate_setting: x[3],
                    class: x[5],
                    sub_class: x[6],
                    protocol: x[7],
                    interface_str: None,
                    endpoints: SmallVec::new(),
                    unknown_descs: SmallVec::new(),
                });
            }
            5 => {
                if len < 7 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "truncated endpoint descriptor",
                    ));
                }
                let Some(iface) = interface_descs.last_mut() else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "endpoint descriptor appeared before any interface descriptor",
                    ));
                };
                let endp = EndpDesc {
                    kind: 5,
                    address: x[2],
                    attributes: x[3],
                    max_packet_size: le16(x, 4),
                    interval: x[6],
                    ssc: None,
                    sspc: None,
                };
                let dci = endp.xhci_dci();
                if dci < 2 || dci > 31 || !cur_iface_seen_dcis.insert(dci) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "invalid or duplicate endpoint address {:#x} on interface {} alt {}",
                            endp.address, iface.number, iface.alternate_setting
                        ),
                    ));
                }
                iface.endpoints.push(endp);
                can_attach_ssc = true;
            }
            0x30 => {
                if len < 6 || !can_attach_ssc {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid or misplaced SuperSpeed companion descriptor",
                    ));
                }
                let Some(ep) = interface_descs
                    .last_mut()
                    .and_then(|iface| iface.endpoints.last_mut())
                else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "SuperSpeed companion descriptor without endpoint",
                    ));
                };
                if ep.ssc.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "duplicate SuperSpeed companion descriptor",
                    ));
                }
                ep.ssc = Some(SuperSpeedCmp {
                    kind: 0x30,
                    max_burst: x[2],
                    attributes: x[3],
                    bytes_per_interval: le16(x, 4),
                });
                can_attach_ssc = false;
            }
            kind => {
                can_attach_ssc = false;
                let u = UnknownDesc {
                    len: x[0],
                    kind,
                    all_bytes: x.to_vec(),
                };
                match interface_descs.last_mut() {
                    Some(iface) => iface.unknown_descs.push(u),
                    None => unknown_descs.push(u),
                }
            }
        }
        i += len;
    }

    finalize_iface(&interface_descs, &mut cur_declared_eps)?;

    if iface_alts.len() != usize::from(expected_num_interfaces) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "configuration {} declared {} interface(s) but contained {}",
                configuration_value,
                expected_num_interfaces,
                iface_alts.len()
            ),
        ));
    }
    for (expected_if, (&actual_if, alts)) in iface_alts.iter().enumerate() {
        if usize::from(actual_if) != expected_if
            || !alts
                .iter()
                .copied()
                .enumerate()
                .all(|(expected_alt, actual_alt)| usize::from(actual_alt) == expected_alt)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "configuration {} has non-contiguous interface or alternate numbering",
                    configuration_value
                ),
            ));
        }
    }

    Ok(ConfDesc {
        kind: 2,
        configuration_value,
        configuration: None,
        attributes: all[7],
        max_power: all[8],
        interface_descs,
        unknown_descs,
    })
}

fn validate_device_descriptor_bytes(d: &[u8]) -> io::Result<()> {
    if d.len() != 18 || d[0] != 18 || d[1] != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid or short USB device descriptor",
        ));
    }
    if d[17] == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "device descriptor declares zero configurations",
        ));
    }
    Ok(())
}

/// Descriptors as xhcid's DevDesc.
fn enumerate<W: Write>(link: &Link<W>) -> io::Result<DevDesc> {
    let d = link.get_descriptor(1, 0, 0, 18)?;
    validate_device_descriptor_bytes(&d)?;
    let lang = if d[14] != 0 || d[15] != 0 || d[16] != 0 {
        link.get_optional_descriptor(3, 0, 0, 255)?
            .filter(|l| l.len() >= 4)
            .map(|l| le16(&l, 2))
            .unwrap_or(0x409)
    } else {
        0
    };
    let mut config_descs = SmallVec::new();
    let mut seen_configs = BTreeSet::new();
    for index in 0..d[17] {
        let head = link.get_descriptor(2, index, 0, 9)?;
        if head.len() < 9 || head[1] != 2 || usize::from(head[0]) < 9 {
            return Err(io::Error::other("short configuration descriptor"));
        }
        let total = usize::from(le16(&head, 2));
        if total < usize::from(head[0]) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "configuration descriptor total length smaller than header",
            ));
        }
        let all = link.get_descriptor(2, index, 0, total)?;
        if all.len() < 9 || usize::from(le16(&all, 2)) != total {
            // fields 5, 7 and 8 are read below
            return Err(io::Error::other("short configuration descriptor"));
        }
        let conf = parse_config_descriptor_bytes(&all)?;
        if !seen_configs.insert(conf.configuration_value) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("duplicate configuration value {}", conf.configuration_value),
            ));
        }
        config_descs.push(conf);
    }
    Ok(DevDesc {
        kind: 1,
        usb: le16(&d, 2),
        class: d[4],
        sub_class: d[5],
        protocol: d[6],
        packet_size: d[7],
        vendor: le16(&d, 8),
        product: le16(&d, 10),
        release: le16(&d, 12),
        manufacturer_str: link.string(d[14], lang)?,
        product_str: link.string(d[15], lang)?,
        serial_str: link.string(d[16], lang)?,
        config_descs,
    })
}

#[derive(Default)]
struct ReqSlot {
    pending: Option<PortReq>,
    in_flight: bool,
    in_flight_cancel: Option<Arc<UrbCancelHandle>>,
}

#[derive(Default)]
struct ConfigureSlot {
    in_flight: bool,
    in_flight_cancel: Option<Arc<UrbCancelHandle>>,
}

enum Handle {
    Root,
    Port,
    Desc(Arc<[u8]>),
    State(&'static [u8]),
    Req(ReqSlot),
    Configure(ConfigureSlot),
    Attach,
    Endpoints(Arc<[u8]>),
    EpCtl { ep: u8, session_id: u64 },
    EpData { ep: u8, session_id: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum EpIfState {
    Init,
    WaitingForStatus,
    WaitingForDataPipe {
        direction: XhciEndpCtlDirection,
        bytes_to_transfer: u32,
        bytes_transferred: u32,
    },
    WaitingForTransferResult(PortTransferStatus),
}

impl Default for EpIfState {
    fn default() -> Self {
        Self::Init
    }
}

#[derive(Default)]
struct EpState {
    if_state: EpIfState,
    /// The device stalled it; cleared by Reset (`CLEAR_FEATURE(ENDPOINT_HALT)`).
    halted: bool,
    /// A USB/IP URB for this endpoint is currently running on the link.
    in_flight: bool,
    /// Exclusive caller `(dirfd, pid)` that owns the active endpoint session.
    session_owner: Option<(usize, usize)>,
    /// Active exclusive control handle ID (`endpoints/<n>/ctl`), if open.
    ctl_owner: Option<usize>,
    /// Active exclusive data handle ID (`endpoints/<n>/data`), if open.
    data_owner: Option<usize>,
    /// Active exclusive session ID, present while at least one handle of the session is open.
    session_id: Option<u64>,
    /// Whether a `ctl` handle was already opened in the current session.
    ctl_opened_in_session: bool,
    /// Whether a `data` handle was already opened in the current session.
    data_opened_in_session: bool,
    /// Set if the owning session closed/retired while an URB was `in_flight`.
    abandoned_in_flight: bool,
    in_flight_cancel: Option<Arc<UrbCancelHandle>>,
    next_session_id: u64,
    reset_epoch: u64,
}

#[derive(Default)]
struct UsbState {
    configured_cfg: Option<u8>,
    configured_alts: Vec<(u8, u8)>,
    config_epoch: u64,
    /// Active endpoints keyed by 1-based configuration-wide endpoint number (`endpoints/<n>`).
    endpoints: BTreeMap<u8, EndpDesc>,
    eps: BTreeMap<u8, EpState>,
    handles: BTreeMap<usize, Handle>,
    next: usize,
}

struct ConfigureGate {
    busy: Arc<Mutex<bool>>,
    cv: Arc<Condvar>,
}

struct ConfigureGateGuard<'a> {
    busy: &'a Arc<Mutex<bool>>,
    cv: &'a Arc<Condvar>,
}

impl Drop for ConfigureGateGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut busy) = self.busy.lock() {
            *busy = false;
            self.cv.notify_all();
        }
    }
}

impl ConfigureGate {
    fn new() -> Self {
        Self {
            busy: Arc::new(Mutex::new(false)),
            cv: Arc::new(Condvar::new()),
        }
    }

    fn acquire(&self, cancel: Option<&Arc<UrbCancelHandle>>) -> Result<ConfigureGateGuard<'_>> {
        struct CancelHookGuard<'a> {
            cancel: Option<&'a Arc<UrbCancelHandle>>,
        }
        impl Drop for CancelHookGuard<'_> {
            fn drop(&mut self) {
                if let Some(c) = self.cancel {
                    c.set_on_cancel(None);
                }
            }
        }

        if let Some(c) = cancel {
            let busy_w = Arc::clone(&self.busy);
            let cv_w = Arc::clone(&self.cv);
            c.set_on_cancel(Some(Arc::new(move || {
                let _g = busy_w.lock().unwrap();
                cv_w.notify_all();
            })));
        }
        let _hook_guard = CancelHookGuard { cancel };
        let mut busy = self.busy.lock().unwrap();
        while *busy {
            if cancel.map_or(false, |c| c.is_cancelled()) {
                return Err(Error::new(ECANCELED));
            }
            busy = self.cv.wait(busy).unwrap();
        }
        if cancel.map_or(false, |c| c.is_cancelled()) {
            return Err(Error::new(ECANCELED));
        }
        *busy = true;
        Ok(ConfigureGateGuard {
            busy: &self.busy,
            cv: &self.cv,
        })
    }
}

struct Usb<W: Write = File> {
    name: String,
    link: Arc<Link<W>>,
    desc: DevDesc,
    desc_json: Arc<[u8]>,
    configure_gate: ConfigureGate,
    state: Arc<Mutex<UsbState>>,
}

struct UsbScheme<W: Write = File>(Arc<Usb<W>>, Arc<UrbCancelHandle>);

#[derive(Debug)]
struct QubesConfigPlan {
    config_value: u8,
    active_alts: Vec<(u8, u8)>,
    active_endpoints: BTreeMap<u8, EndpDesc>,
    must_set_interface: Option<(u8, u8)>,
}

fn plan_qubes_config(desc: &DevDesc, req: &ConfigureEndpointsReq) -> Result<QubesConfigPlan> {
    if req.config_desc == 0 || req.interface_desc.is_some() != req.alternate_setting.is_some() {
        return Err(Error::new(EINVAL));
    }

    let conf = desc
        .config_descs
        .iter()
        .find(|c| c.configuration_value == req.config_desc)
        .ok_or(Error::new(EINVAL))?;

    let mut iface_alts: BTreeMap<u8, BTreeSet<u8>> = BTreeMap::new();
    for if_desc in conf.interface_descs.iter() {
        if !iface_alts
            .entry(if_desc.number)
            .or_default()
            .insert(if_desc.alternate_setting)
        {
            return Err(Error::new(EIO));
        }
    }
    for (expected_if, (&actual_if, alts)) in iface_alts.iter().enumerate() {
        if usize::from(actual_if) != expected_if
            || !alts
                .iter()
                .copied()
                .enumerate()
                .all(|(expected_alt, actual_alt)| usize::from(actual_alt) == expected_alt)
        {
            return Err(Error::new(EIO));
        }
    }

    if let (Some(ifnum), Some(alt)) = (req.interface_desc, req.alternate_setting) {
        if !iface_alts
            .get(&ifnum)
            .map(|alts| alts.contains(&alt))
            .unwrap_or(false)
        {
            return Err(Error::new(EINVAL));
        }
    }

    let mut active_alts = Vec::with_capacity(iface_alts.len());
    for &ifnum in iface_alts.keys() {
        let alt = if req.interface_desc == Some(ifnum) {
            req.alternate_setting.unwrap_or(0)
        } else {
            0
        };
        active_alts.push((ifnum, alt));
    }

    let active_set: BTreeSet<(u8, u8)> = active_alts.iter().copied().collect();
    let mut active_endpoints = BTreeMap::new();
    let mut seen_dcis = BTreeSet::new();
    for entry in conf.try_indexed_endpoints() {
        let (flat_idx, if_desc, ep_desc) = entry?;
        if !active_set.contains(&(if_desc.number, if_desc.alternate_setting)) {
            continue;
        }
        let dci = ep_desc.xhci_dci();
        if dci < 2 || dci > 31 || !seen_dcis.insert(dci) {
            return Err(Error::new(EIO));
        }
        active_endpoints.insert(flat_idx, *ep_desc);
    }

    let must_set_interface = match (req.interface_desc, req.alternate_setting) {
        (Some(ifnum), Some(alt)) => {
            let has_other_alt = iface_alts.get(&ifnum).map(|a| a.len() > 1).unwrap_or(false);
            if alt != 0 || has_other_alt {
                Some((ifnum, alt))
            } else {
                None
            }
        }
        _ => None,
    };

    Ok(QubesConfigPlan {
        config_value: conf.configuration_value,
        active_alts,
        active_endpoints,
        must_set_interface,
    })
}

#[cfg(test)]
fn apply_qubes_configure(
    desc: &DevDesc,
    configured_cfg: &mut Option<u8>,
    configured_alts: &mut Vec<(u8, u8)>,
    endpoints: &mut BTreeMap<u8, EndpDesc>,
    eps: &mut BTreeMap<u8, EpState>,
    req: &ConfigureEndpointsReq,
    mut send_ctrl: impl FnMut(u8, u8, u16, u16) -> Result<i32>,
) -> Result<()> {
    let plan = plan_qubes_config(desc, req)?;
    if let Some(existing) = *configured_cfg {
        if existing == plan.config_value && *configured_alts == plan.active_alts {
            return Ok(());
        }
        return Err(Error::new(EBUSY));
    }

    let cfg_status = send_ctrl(0x00, 9, u16::from(plan.config_value), 0)?;
    if cfg_status != 0 {
        log(&format!(
            "SET_CONFIGURATION {}: status {}",
            plan.config_value, cfg_status
        ));
        return Err(Error::new(EIO));
    }
    if let Some((ifnum, alt)) = plan.must_set_interface {
        let if_status = send_ctrl(0x01, 11, u16::from(alt), u16::from(ifnum))?;
        if if_status != 0 {
            log(&format!("SET_INTERFACE {ifnum}/{alt}: status {if_status}"));
            return Err(Error::new(EIO));
        }
    }

    *configured_cfg = Some(plan.config_value);
    *configured_alts = plan.active_alts;
    *endpoints = plan.active_endpoints;
    eps.clear();
    Ok(())
}

fn link_gone(name: &str, e: io::Error) -> Error {
    log(&format!("{name}: {e}"));
    Error::new(ENODEV)
}

fn urb_status_to_result(status: i32) -> Result<()> {
    if status != 0 {
        Err(Error::new(if status == EPIPE {
            syscall::EPIPE
        } else {
            EIO
        }))
    } else {
        Ok(())
    }
}

enum RawReqWriteAction {
    Done(usize),
    SubmitNoData(PortReq, usize),
    SubmitOut(PortReq, Vec<u8>),
}

fn begin_qubes_raw_req_write(slot: &mut ReqSlot, buf: &[u8]) -> Result<RawReqWriteAction> {
    if slot.in_flight {
        return Err(Error::new(EBUSY));
    }
    match slot.pending {
        None => {
            let req: PortReq = serde_json::from_slice(buf).map_err(|_| Error::new(EINVAL))?;
            validate_raw_port_req(&req)?;
            if !req.transfers_data {
                slot.in_flight = true;
                Ok(RawReqWriteAction::SubmitNoData(req, buf.len()))
            } else {
                slot.pending = Some(req);
                Ok(RawReqWriteAction::Done(buf.len()))
            }
        }
        Some(req) if req.direction == PortReqDirection::HostToDevice => {
            if buf.len() != usize::from(req.length) {
                return Err(Error::new(EINVAL));
            }
            slot.pending = None;
            slot.in_flight = true;
            Ok(RawReqWriteAction::SubmitOut(req, buf.to_vec()))
        }
        Some(_) => Err(Error::new(EBADF)),
    }
}

fn finish_qubes_raw_req_write(expected_len: usize, res: Result<Urb>) -> Result<()> {
    let u = res?;
    urb_status_to_result(u.status)?;
    if u.actual != expected_len {
        return Err(Error::new(EIO));
    }
    Ok(())
}

fn begin_qubes_raw_req_read(slot: &mut ReqSlot, buf_len: usize) -> Result<PortReq> {
    if slot.in_flight {
        return Err(Error::new(EBUSY));
    }
    match slot.pending {
        Some(req) if req.direction == PortReqDirection::DeviceToHost => {
            if buf_len != usize::from(req.length) {
                return Err(Error::new(EINVAL));
            }
            slot.pending = None;
            slot.in_flight = true;
            Ok(req)
        }
        None | Some(_) => Err(Error::new(EBADF)),
    }
}

fn finish_qubes_raw_req_read(buf: &mut [u8], res: Result<Urb>) -> Result<usize> {
    let u = res?;
    urb_status_to_result(u.status)?;
    if u.actual != u.data.len() || u.data.len() > buf.len() {
        return Err(Error::new(EIO));
    }
    buf[..u.data.len()].copy_from_slice(&u.data);
    Ok(u.data.len())
}

#[cfg(test)]
fn apply_qubes_raw_req_write(
    slot: &mut Option<PortReq>,
    buf: &[u8],
    mut send_ctrl: impl FnMut(u8, u8, u16, u16, &[u8], usize) -> Result<Urb>,
) -> Result<usize> {
    let mut req_slot = ReqSlot {
        pending: *slot,
        in_flight: false,
        ..ReqSlot::default()
    };
    let action = begin_qubes_raw_req_write(&mut req_slot, buf)?;
    *slot = req_slot.pending;
    match action {
        RawReqWriteAction::Done(written) => Ok(written),
        RawReqWriteAction::SubmitNoData(req, written) => {
            let res = send_ctrl(
                Usb::<File>::port_req_setup(&req),
                req.request,
                req.value,
                req.index,
                &[],
                0,
            );
            finish_qubes_raw_req_write(0, res)?;
            Ok(written)
        }
        RawReqWriteAction::SubmitOut(req, data) => {
            let res = send_ctrl(
                Usb::<File>::port_req_setup(&req),
                req.request,
                req.value,
                req.index,
                &data,
                0,
            );
            finish_qubes_raw_req_write(data.len(), res)?;
            Ok(data.len())
        }
    }
}

#[cfg(test)]
fn apply_qubes_raw_req_read(
    slot: &mut Option<PortReq>,
    buf: &mut [u8],
    mut send_ctrl: impl FnMut(u8, u8, u16, u16, &[u8], usize) -> Result<Urb>,
) -> Result<usize> {
    let mut req_slot = ReqSlot {
        pending: *slot,
        in_flight: false,
        ..ReqSlot::default()
    };
    let req = begin_qubes_raw_req_read(&mut req_slot, buf.len())?;
    *slot = req_slot.pending;
    let res = send_ctrl(
        Usb::<File>::port_req_setup(&req),
        req.request,
        req.value,
        req.index,
        &[],
        usize::from(req.length),
    );
    finish_qubes_raw_req_read(buf, res)
}

fn ep_matches_transfer_dir(ep: &EndpDesc, direction: XhciEndpCtlDirection) -> bool {
    match direction {
        XhciEndpCtlDirection::In => ep.direction() == EndpDirection::In,
        XhciEndpCtlDirection::Out => ep.direction() == EndpDirection::Out,
        XhciEndpCtlDirection::NoData => {
            matches!(ep.direction(), EndpDirection::In | EndpDirection::Out)
        }
    }
}

fn begin_qubes_ep_reset(
    endpoints: &BTreeMap<u8, EndpDesc>,
    eps: &mut BTreeMap<u8, EpState>,
    n: u8,
    no_clear_feature: bool,
) -> Result<u8> {
    let ep = endpoints.get(&n).copied().ok_or(Error::new(ENOENT))?;
    if no_clear_feature {
        return Err(Error::new(EINVAL));
    }
    let st = eps.entry(n).or_default();
    if st.in_flight {
        return Err(Error::new(EBUSY));
    }
    st.in_flight = true;
    Ok(ep.address)
}

fn finish_qubes_ep_reset(
    eps: &mut BTreeMap<u8, EpState>,
    n: u8,
    ep_addr: u8,
    res: Result<i32>,
) -> Result<()> {
    let st = eps.entry(n).or_default();
    st.in_flight = false;
    let status = res?;
    st.if_state = EpIfState::Init;
    if status != 0 {
        log(&format!(
            "clear halt on endpoint {ep_addr:#x}: status {status}"
        ));
        st.halted = true;
        return Err(Error::new(if status == EPIPE {
            syscall::EPIPE
        } else {
            EIO
        }));
    }
    st.halted = false;
    st.reset_epoch = st.reset_epoch.wrapping_add(1);
    Ok(())
}

#[cfg(test)]
fn apply_qubes_ep_reset(
    endpoints: &BTreeMap<u8, EndpDesc>,
    eps: &mut BTreeMap<u8, EpState>,
    n: u8,
    no_clear_feature: bool,
    mut send_clear_halt: impl FnMut(u8) -> Result<i32>,
) -> Result<()> {
    let addr = begin_qubes_ep_reset(endpoints, eps, n, no_clear_feature)?;
    // CLEAR_FEATURE(ENDPOINT_HALT); usbip-host turns it into usb_clear_halt.
    let res = send_clear_halt(addr);
    finish_qubes_ep_reset(eps, n, addr, res)
}

enum QubesCtlWriteAction {
    Done,
    SubmitNoData(EndpDesc),
    SendClearHalt(u8),
}

fn begin_qubes_ep_ctl_write(
    endpoints: &BTreeMap<u8, EndpDesc>,
    eps: &mut BTreeMap<u8, EpState>,
    n: u8,
    req: XhciEndpCtlReq,
) -> Result<QubesCtlWriteAction> {
    let ep = endpoints.get(&n).copied().ok_or(Error::new(ENOENT))?;
    match req {
        XhciEndpCtlReq::Status => {
            let st = eps.entry(n).or_default();
            if st.in_flight || st.if_state != EpIfState::Init {
                return Err(Error::new(EBADF));
            }
            st.if_state = EpIfState::WaitingForStatus;
            Ok(QubesCtlWriteAction::Done)
        }
        XhciEndpCtlReq::Transfer { direction, count } => {
            if ep.is_isoch() {
                return Err(Error::new(ENOSYS));
            }
            if direction == XhciEndpCtlDirection::NoData && count != 0 {
                return Err(Error::new(EINVAL));
            }
            let st = eps.entry(n).or_default();
            if st.in_flight || st.if_state != EpIfState::Init || !ep_matches_transfer_dir(&ep, direction)
            {
                return Err(Error::new(EBADF));
            }
            if st.halted {
                return Err(Error::new(syscall::EPIPE));
            }
            if direction == XhciEndpCtlDirection::NoData {
                st.in_flight = true;
                Ok(QubesCtlWriteAction::SubmitNoData(ep))
            } else {
                st.if_state = EpIfState::WaitingForDataPipe {
                    direction,
                    bytes_to_transfer: count,
                    bytes_transferred: 0,
                };
                Ok(QubesCtlWriteAction::Done)
            }
        }
        XhciEndpCtlReq::Reset { no_clear_feature } => {
            let addr = begin_qubes_ep_reset(endpoints, eps, n, no_clear_feature)?;
            Ok(QubesCtlWriteAction::SendClearHalt(addr))
        }
        _ => Err(Error::new(EBADF)),
    }
}

fn finish_qubes_ep_nodata(
    eps: &mut BTreeMap<u8, EpState>,
    n: u8,
    res: Result<PortTransferStatus>,
) -> Result<()> {
    let st = eps.entry(n).or_default();
    st.in_flight = false;
    let status = res?;
    if status.bytes_transferred > 0 {
        return Err(Error::new(EIO));
    }
    st.halted |= status.kind == PortTransferStatusKind::Stalled;
    st.if_state = EpIfState::WaitingForTransferResult(status);
    Ok(())
}

#[cfg(test)]
fn apply_qubes_ep_ctl_write<C>(
    endpoints: &BTreeMap<u8, EndpDesc>,
    eps: &mut BTreeMap<u8, EpState>,
    n: u8,
    req: XhciEndpCtlReq,
    ctx: &mut C,
    mut send_clear_halt: impl FnMut(&mut C, u8) -> Result<i32>,
    mut submit_nodata: impl FnMut(&mut C) -> Result<PortTransferStatus>,
) -> Result<()> {
    match begin_qubes_ep_ctl_write(endpoints, eps, n, req)? {
        QubesCtlWriteAction::Done => Ok(()),
        QubesCtlWriteAction::SubmitNoData(_) => {
            let res = submit_nodata(ctx);
            finish_qubes_ep_nodata(eps, n, res)
        }
        QubesCtlWriteAction::SendClearHalt(addr) => {
            let res = send_clear_halt(ctx, addr);
            finish_qubes_ep_reset(eps, n, addr, res)
        }
    }
}

fn apply_qubes_ep_ctl_read(
    endpoints: &BTreeMap<u8, EndpDesc>,
    eps: &mut BTreeMap<u8, EpState>,
    n: u8,
    buf: &mut [u8],
) -> Result<usize> {
    endpoints.get(&n).ok_or(Error::new(ENOENT))?;
    let st = eps.entry(n).or_default();
    let (res, consume) = match st.if_state {
        EpIfState::Init if st.in_flight => (XhciEndpCtlRes::Pending, false),
        EpIfState::Init => (XhciEndpCtlRes::Idle, false),
        EpIfState::WaitingForDataPipe { .. } => (XhciEndpCtlRes::Pending, false),
        EpIfState::WaitingForStatus => (
            XhciEndpCtlRes::Status(if st.halted {
                EndpointStatus::Halted
            } else {
                EndpointStatus::Enabled
            }),
            true,
        ),
        EpIfState::WaitingForTransferResult(status) => (XhciEndpCtlRes::TransferResult(status), true),
    };
    let json = serde_json::to_vec(&res).map_err(|_| Error::new(EIO))?;
    if buf.len() < json.len() {
        return Err(Error::new(EIO));
    }
    buf[..json.len()].copy_from_slice(&json);
    if consume {
        st.if_state = EpIfState::Init;
    }
    Ok(json.len())
}

fn begin_qubes_ep_data_op(
    endpoints: &BTreeMap<u8, EndpDesc>,
    eps: &mut BTreeMap<u8, EpState>,
    n: u8,
    expected_dir: XhciEndpCtlDirection,
    buf_len: usize,
) -> Result<EndpDesc> {
    let ep = endpoints.get(&n).copied().ok_or(Error::new(ENOENT))?;
    if ep.is_isoch() {
        return Err(Error::new(ENOSYS));
    }
    // Wrong direction rejects with EBADF without clearing any valid pending transfer state.
    if !ep_matches_transfer_dir(&ep, expected_dir) {
        return Err(Error::new(EBADF));
    }
    let st = eps.get_mut(&n).ok_or(Error::new(EBADF))?;
    let EpIfState::WaitingForDataPipe {
        direction,
        bytes_to_transfer,
        bytes_transferred,
    } = st.if_state
    else {
        return Err(Error::new(EBADF));
    };
    if direction != expected_dir || st.in_flight {
        return Err(Error::new(EBADF));
    }
    if st.halted {
        st.if_state = EpIfState::Init;
        return Err(Error::new(syscall::EPIPE));
    }
    let remaining = bytes_to_transfer.saturating_sub(bytes_transferred) as usize;
    if buf_len > remaining {
        st.if_state = EpIfState::Init;
        return Err(Error::new(EINVAL));
    }
    st.in_flight = true;
    Ok(ep)
}

fn finish_qubes_ep_data_read(
    eps: &mut BTreeMap<u8, EpState>,
    n: u8,
    buf: &mut [u8],
    res: Result<(PortTransferStatus, Vec<u8>)>,
) -> Result<usize> {
    let st = eps.entry(n).or_default();
    st.in_flight = false;
    let (status, data) = match res {
        Ok(ok) => ok,
        Err(e) => {
            st.if_state = EpIfState::Init;
            return Err(e);
        }
    };
    if data.len() > buf.len() || status.bytes_transferred as usize != data.len() {
        st.if_state = EpIfState::Init;
        return Err(Error::new(EIO));
    }
    let EpIfState::WaitingForDataPipe {
        direction: XhciEndpCtlDirection::In,
        bytes_to_transfer,
        bytes_transferred,
    } = st.if_state
    else {
        return Err(Error::new(EBADF));
    };
    buf[..data.len()].copy_from_slice(&data);
    st.halted |= status.kind == PortTransferStatusKind::Stalled;
    let new_transferred = bytes_transferred.saturating_add(status.bytes_transferred);
    if new_transferred >= bytes_to_transfer || status.kind != PortTransferStatusKind::Success {
        st.if_state = EpIfState::WaitingForTransferResult(PortTransferStatus {
            kind: status.kind,
            bytes_transferred: new_transferred,
        });
    } else {
        st.if_state = EpIfState::WaitingForDataPipe {
            direction: XhciEndpCtlDirection::In,
            bytes_to_transfer,
            bytes_transferred: new_transferred,
        };
    }
    Ok(data.len())
}

fn finish_qubes_ep_data_write(
    eps: &mut BTreeMap<u8, EpState>,
    n: u8,
    buf_len: usize,
    res: Result<PortTransferStatus>,
) -> Result<usize> {
    let st = eps.entry(n).or_default();
    st.in_flight = false;
    let status = match res {
        Ok(ok) => ok,
        Err(e) => {
            st.if_state = EpIfState::Init;
            return Err(e);
        }
    };
    if status.bytes_transferred as usize > buf_len {
        st.if_state = EpIfState::Init;
        return Err(Error::new(EIO));
    }
    let EpIfState::WaitingForDataPipe {
        direction: XhciEndpCtlDirection::Out,
        bytes_to_transfer,
        bytes_transferred,
    } = st.if_state
    else {
        return Err(Error::new(EBADF));
    };
    st.halted |= status.kind == PortTransferStatusKind::Stalled;
    let new_transferred = bytes_transferred.saturating_add(status.bytes_transferred);
    if new_transferred >= bytes_to_transfer || status.kind != PortTransferStatusKind::Success {
        st.if_state = EpIfState::WaitingForTransferResult(PortTransferStatus {
            kind: status.kind,
            bytes_transferred: new_transferred,
        });
    } else {
        st.if_state = EpIfState::WaitingForDataPipe {
            direction: XhciEndpCtlDirection::Out,
            bytes_to_transfer,
            bytes_transferred: new_transferred,
        };
    }
    Ok(status.bytes_transferred as usize)
}

#[cfg(test)]
fn apply_qubes_ep_data_read(
    endpoints: &BTreeMap<u8, EndpDesc>,
    eps: &mut BTreeMap<u8, EpState>,
    n: u8,
    buf: &mut [u8],
    mut run_in: impl FnMut(usize) -> Result<(PortTransferStatus, Vec<u8>)>,
) -> Result<usize> {
    begin_qubes_ep_data_op(endpoints, eps, n, XhciEndpCtlDirection::In, buf.len())?;
    let res = run_in(buf.len());
    finish_qubes_ep_data_read(eps, n, buf, res)
}

#[cfg(test)]
fn apply_qubes_ep_data_write(
    endpoints: &BTreeMap<u8, EndpDesc>,
    eps: &mut BTreeMap<u8, EpState>,
    n: u8,
    buf: &[u8],
    mut run_out: impl FnMut(&[u8]) -> Result<PortTransferStatus>,
) -> Result<usize> {
    begin_qubes_ep_data_op(endpoints, eps, n, XhciEndpCtlDirection::Out, buf.len())?;
    let res = run_out(buf);
    finish_qubes_ep_data_write(eps, n, buf.len(), res)
}

fn submit_error_to_syscall(name: &str, err: SubmitError) -> Error {
    match err {
        SubmitError::Cancelled(_) => Error::new(ECANCELED),
        SubmitError::Io(e) => link_gone(name, e),
    }
}

struct EpTransferOutcome {
    res: Result<(PortTransferStatus, Vec<u8>)>,
    unlinked_stalled: bool,
}

fn submit_ep_transfer_cancellable<W: Write>(
    name: &str,
    link: &Link<W>,
    ep: EndpDesc,
    expected_dir: XhciEndpCtlDirection,
    out: &[u8],
    in_len: usize,
    cancel: Option<&Arc<UrbCancelHandle>>,
    late_stall: Option<LateStallTag>,
) -> EpTransferOutcome {
    let err_out = |errno| EpTransferOutcome {
        res: Err(Error::new(errno)),
        unlinked_stalled: false,
    };
    if ep.is_isoch() {
        return err_out(ENOSYS);
    }
    if !ep_matches_transfer_dir(&ep, expected_dir) {
        return err_out(EBADF);
    }
    let buffer_dir_ok = match expected_dir {
        XhciEndpCtlDirection::In => out.is_empty(),
        XhciEndpCtlDirection::Out => in_len == 0,
        XhciEndpCtlDirection::NoData => out.is_empty() && in_len == 0,
    };
    if !buffer_dir_ok {
        return err_out(EINVAL);
    }
    let dir_in = ep.direction() == EndpDirection::In;
    let interval = if ep.is_interrupt() {
        usbip_interrupt_interval(link.speed(), ep.interval)
    } else {
        0
    };
    let u = match link.submit_cancellable(
        ep.address,
        dir_in,
        [0; 8],
        out,
        in_len,
        interval,
        cancel,
        late_stall,
    ) {
        Ok(u) => u,
        Err(err) => {
            let unlinked_stalled = matches!(err, SubmitError::Cancelled(Some(EPIPE)));
            return EpTransferOutcome {
                res: Err(submit_error_to_syscall(name, err)),
                unlinked_stalled,
            };
        }
    };
    let requested = if expected_dir == XhciEndpCtlDirection::NoData {
        0
    } else if dir_in {
        in_len
    } else {
        out.len()
    };
    if u.actual > requested || (dir_in && u.data.len() != u.actual) || (!dir_in && !u.data.is_empty())
    {
        return err_out(EIO);
    }
    if u32::try_from(u.actual).is_err() {
        return err_out(EIO);
    }
    EpTransferOutcome {
        res: Ok((transfer_status(&u, requested), u.data)),
        unlinked_stalled: false,
    }
}

fn transfer_status(u: &Urb, requested: usize) -> PortTransferStatus {
    let kind = match u.status {
        0 if u.actual < requested => PortTransferStatusKind::ShortPacket,
        0 => PortTransferStatusKind::Success,
        EPIPE => PortTransferStatusKind::Stalled,
        _ => PortTransferStatusKind::Unknown,
    };
    PortTransferStatus {
        kind,
        bytes_transferred: u.actual as u32,
    }
}

struct EpInFlightGuard<'a, W: Write> {
    usb: &'a Usb<W>,
    n: u8,
    session_id: u64,
    active: bool,
}

impl<W: Write> EpInFlightGuard<'_, W> {
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl<W: Write> Drop for EpInFlightGuard<'_, W> {
    fn drop(&mut self) {
        if self.active {
            if let Ok(mut state) = self.usb.state.lock() {
                if let Some(st) = state.eps.get_mut(&self.n) {
                    if st.session_id == Some(self.session_id) || st.abandoned_in_flight {
                        st.in_flight = false;
                        st.abandoned_in_flight = false;
                        st.in_flight_cancel = None;
                        st.if_state = EpIfState::Init;
                    }
                }
            }
        }
    }
}

struct ReqInFlightGuard<'a, W: Write> {
    usb: &'a Usb<W>,
    id: usize,
    active: bool,
}

impl<W: Write> ReqInFlightGuard<'_, W> {
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl<W: Write> Drop for ReqInFlightGuard<'_, W> {
    fn drop(&mut self) {
        if self.active {
            if let Ok(mut state) = self.usb.state.lock() {
                if let Some(Handle::Req(slot)) = state.handles.get_mut(&self.id) {
                    slot.in_flight = false;
                    slot.in_flight_cancel = None;
                }
            }
        }
    }
}

struct ConfigureInFlightGuard<'a, W: Write> {
    usb: &'a Usb<W>,
    id: usize,
    active: bool,
}

impl<W: Write> ConfigureInFlightGuard<'_, W> {
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl<W: Write> Drop for ConfigureInFlightGuard<'_, W> {
    fn drop(&mut self) {
        if self.active {
            if let Ok(mut state) = self.usb.state.lock() {
                if let Some(Handle::Configure(slot)) = state.handles.get_mut(&self.id) {
                    slot.in_flight = false;
                    slot.in_flight_cancel = None;
                }
            }
        }
    }
}

impl<W: Write> Usb<W> {
    fn new(name: String, link: Arc<Link<W>>, desc: DevDesc, desc_json: Vec<u8>) -> Self {
        let state = Arc::new(Mutex::new(UsbState::default()));
        let state_weak = Arc::downgrade(&state);
        link.set_on_late_stall(Arc::new(move |tag| {
            if let Some(state_arc) = state_weak.upgrade() {
                if let Ok(mut st) = state_arc.lock() {
                    if st.config_epoch == tag.config_epoch {
                        if let Some(ep) = st.eps.get_mut(&tag.ep) {
                            if ep.reset_epoch == tag.reset_epoch {
                                ep.halted = true;
                            }
                        }
                    }
                }
            }
        }));
        Self {
            name,
            link,
            desc,
            desc_json: Arc::from(desc_json),
            configure_gate: ConfigureGate::new(),
            state,
        }
    }

    fn insert_handle(state: &mut UsbState, h: Handle) -> usize {
        state.next += 1;
        state.handles.insert(state.next, h);
        state.next
    }

    fn port_req_setup(req: &PortReq) -> u8 {
        let dir = match req.direction {
            PortReqDirection::DeviceToHost => 0x80,
            PortReqDirection::HostToDevice => 0,
        };
        let ty = match req.req_type {
            PortReqTy::Standard => 0,
            PortReqTy::Class => 1 << 5,
            PortReqTy::Vendor => 2 << 5,
        };
        let rcpt = match req.req_recipient {
            PortReqRecipient::Device => 0,
            PortReqRecipient::Interface => 1,
            PortReqRecipient::Endpoint => 2,
            PortReqRecipient::Other => 3,
            PortReqRecipient::VendorSpecific => 31,
        };
        dir | ty | rcpt
    }

    #[cfg(test)]
    fn configure(&self, req: &ConfigureEndpointsReq) -> Result<()> {
        self.configure_cancellable(req, None)
    }

    fn configure_cancellable(
        &self,
        req: &ConfigureEndpointsReq,
        cancel: Option<&Arc<UrbCancelHandle>>,
    ) -> Result<()> {
        let _cfg_guard = self.configure_gate.acquire(cancel)?;
        let plan = plan_qubes_config(&self.desc, req)?;
        {
            let state = self.state.lock().unwrap();
            if let Some(existing) = state.configured_cfg {
                if existing == plan.config_value && state.configured_alts == plan.active_alts {
                    return Ok(());
                }
                return Err(Error::new(EBUSY));
            }
            if state.eps.values().any(|s| s.in_flight) {
                return Err(Error::new(EBUSY));
            }
        }

        let cfg_status = self
            .link
            .control_cancellable(0x00, 9, u16::from(plan.config_value), 0, &[], 0, cancel)
            .map(|u| u.status)
            .map_err(|e| submit_error_to_syscall(&self.name, e))?;
        if cfg_status != 0 {
            log(&format!(
                "SET_CONFIGURATION {}: status {}",
                plan.config_value, cfg_status
            ));
            return Err(Error::new(EIO));
        }
        if let Some((ifnum, alt)) = plan.must_set_interface {
            let if_status = self
                .link
                .control_cancellable(0x01, 11, u16::from(alt), u16::from(ifnum), &[], 0, cancel)
                .map(|u| u.status)
                .map_err(|e| submit_error_to_syscall(&self.name, e))?;
            if if_status != 0 {
                log(&format!("SET_INTERFACE {ifnum}/{alt}: status {if_status}"));
                return Err(Error::new(EIO));
            }
        }

        let (active_count, active_alts) = {
            let mut state = self.state.lock().unwrap();
            state.configured_cfg = Some(plan.config_value);
            state.configured_alts = plan.active_alts;
            state.config_epoch = state.config_epoch.wrapping_add(1);
            state.endpoints = plan.active_endpoints;
            state.eps.clear();
            (state.endpoints.len(), state.configured_alts.clone())
        };
        log(&format!(
            "configuration {} active interfaces {:?}: {} endpoint(s)",
            req.config_desc, active_alts, active_count
        ));
        Ok(())
    }

    fn write_configure(
        &self,
        id: usize,
        req: &ConfigureEndpointsReq,
        cancel: &Arc<UrbCancelHandle>,
    ) -> Result<()> {
        {
            let mut state = self.state.lock().unwrap();
            match state.handles.get_mut(&id).ok_or(Error::new(EBADF))? {
                Handle::Configure(slot) => {
                    if slot.in_flight {
                        return Err(Error::new(EBUSY));
                    }
                    slot.in_flight = true;
                    slot.in_flight_cancel = Some(Arc::clone(cancel));
                }
                _ => return Err(Error::new(EBADF)),
            }
        }
        let mut guard = ConfigureInFlightGuard {
            usb: self,
            id,
            active: true,
        };
        let res = self.configure_cancellable(req, Some(cancel));
        let mut state = self.state.lock().unwrap();
        let still_open = if let Some(Handle::Configure(slot)) = state.handles.get_mut(&id) {
            slot.in_flight = false;
            slot.in_flight_cancel = None;
            true
        } else {
            false
        };
        guard.disarm();
        drop(state);
        if !still_open {
            return Err(Error::new(EBADF));
        }
        res
    }

    fn read_raw_req(
        &self,
        id: usize,
        buf: &mut [u8],
        cancel: &Arc<UrbCancelHandle>,
    ) -> Result<usize> {
        let req = {
            let mut state = self.state.lock().unwrap();
            match state.handles.get_mut(&id).ok_or(Error::new(EBADF))? {
                Handle::Req(slot) => {
                    let req = begin_qubes_raw_req_read(slot, buf.len())?;
                    slot.in_flight_cancel = Some(Arc::clone(cancel));
                    req
                }
                _ => return Err(Error::new(EBADF)),
            }
        };
        let mut guard = ReqInFlightGuard {
            usb: self,
            id,
            active: true,
        };
        let res = self
            .link
            .control_cancellable(
                Self::port_req_setup(&req),
                req.request,
                req.value,
                req.index,
                &[],
                usize::from(req.length),
                Some(cancel),
            )
            .map_err(|e| submit_error_to_syscall(&self.name, e));
        let mut state = self.state.lock().unwrap();
        let still_open = if let Some(Handle::Req(slot)) = state.handles.get_mut(&id) {
            slot.in_flight = false;
            slot.in_flight_cancel = None;
            true
        } else {
            false
        };
        guard.disarm();
        drop(state);
        if !still_open {
            return Err(Error::new(EBADF));
        }
        finish_qubes_raw_req_read(buf, res)
    }

    fn write_raw_req(
        &self,
        id: usize,
        buf: &[u8],
        cancel: &Arc<UrbCancelHandle>,
    ) -> Result<usize> {
        let action = {
            let mut state = self.state.lock().unwrap();
            match state.handles.get_mut(&id).ok_or(Error::new(EBADF))? {
                Handle::Req(slot) => {
                    let act = begin_qubes_raw_req_write(slot, buf)?;
                    if !matches!(act, RawReqWriteAction::Done(_)) {
                        slot.in_flight_cancel = Some(Arc::clone(cancel));
                    }
                    act
                }
                _ => return Err(Error::new(EBADF)),
            }
        };
        match action {
            RawReqWriteAction::Done(written) => Ok(written),
            RawReqWriteAction::SubmitNoData(req, written) => {
                let mut guard = ReqInFlightGuard {
                    usb: self,
                    id,
                    active: true,
                };
                let res = self
                    .link
                    .control_cancellable(
                        Self::port_req_setup(&req),
                        req.request,
                        req.value,
                        req.index,
                        &[],
                        0,
                        Some(cancel),
                    )
                    .map_err(|e| submit_error_to_syscall(&self.name, e));
                let mut state = self.state.lock().unwrap();
                let still_open = if let Some(Handle::Req(slot)) = state.handles.get_mut(&id) {
                    slot.in_flight = false;
                    slot.in_flight_cancel = None;
                    true
                } else {
                    false
                };
                guard.disarm();
                drop(state);
                if !still_open {
                    return Err(Error::new(EBADF));
                }
                finish_qubes_raw_req_write(0, res)?;
                Ok(written)
            }
            RawReqWriteAction::SubmitOut(req, data) => {
                let mut guard = ReqInFlightGuard {
                    usb: self,
                    id,
                    active: true,
                };
                let res = self
                    .link
                    .control_cancellable(
                        Self::port_req_setup(&req),
                        req.request,
                        req.value,
                        req.index,
                        &data,
                        0,
                        Some(cancel),
                    )
                    .map_err(|e| submit_error_to_syscall(&self.name, e));
                let mut state = self.state.lock().unwrap();
                let still_open = if let Some(Handle::Req(slot)) = state.handles.get_mut(&id) {
                    slot.in_flight = false;
                    slot.in_flight_cancel = None;
                    true
                } else {
                    false
                };
                guard.disarm();
                drop(state);
                if !still_open {
                    return Err(Error::new(EBADF));
                }
                finish_qubes_raw_req_write(data.len(), res)?;
                Ok(data.len())
            }
        }
    }

    fn write_ep_ctl(
        &self,
        id: usize,
        n: u8,
        session_id: u64,
        req: XhciEndpCtlReq,
        cancel: &Arc<UrbCancelHandle>,
    ) -> Result<()> {
        let (action, late_stall) = {
            let mut state = self.state.lock().unwrap();
            let config_epoch = state.config_epoch;
            let UsbState { endpoints, eps, .. } = &mut *state;
            let st = eps.get(&n).ok_or(Error::new(EBADF))?;
            if st.ctl_owner != Some(id) || st.session_id != Some(session_id) {
                return Err(Error::new(EBADF));
            }
            let act = begin_qubes_ep_ctl_write(endpoints, eps, n, req)?;
            let late_stall = if matches!(
                act,
                QubesCtlWriteAction::SubmitNoData(_) | QubesCtlWriteAction::SendClearHalt(_)
            ) {
                eps.get_mut(&n).map(|st_mut| {
                    st_mut.in_flight_cancel = Some(Arc::clone(cancel));
                    LateStallTag {
                        ep: n,
                        config_epoch,
                        reset_epoch: st_mut.reset_epoch,
                    }
                })
            } else {
                None
            };
            (act, late_stall)
        };
        match action {
            QubesCtlWriteAction::Done => Ok(()),
            QubesCtlWriteAction::SubmitNoData(ep) => {
                let mut guard = EpInFlightGuard {
                    usb: self,
                    n,
                    session_id,
                    active: true,
                };
                let outcome = submit_ep_transfer_cancellable(
                    &self.name,
                    &self.link,
                    ep,
                    XhciEndpCtlDirection::NoData,
                    &[],
                    0,
                    Some(cancel),
                    late_stall,
                );
                let res = outcome.res.map(|(status, _)| status);
                let mut state = self.state.lock().unwrap();
                let out = match state.eps.get_mut(&n) {
                    None => Err(Error::new(EBADF)),
                    Some(st)
                        if st.abandoned_in_flight
                            || st.session_id != Some(session_id)
                            || st.ctl_owner != Some(id) =>
                    {
                        st.in_flight = false;
                        st.abandoned_in_flight = false;
                        st.in_flight_cancel = None;
                        st.if_state = EpIfState::Init;
                        if outcome.unlinked_stalled {
                            st.halted = true;
                        } else if let Ok(status) = res {
                            st.halted |= status.kind == PortTransferStatusKind::Stalled;
                        }
                        Err(Error::new(EBADF))
                    }
                    Some(_) => {
                        if let Some(st_mut) = state.eps.get_mut(&n) {
                            st_mut.in_flight_cancel = None;
                            if outcome.unlinked_stalled {
                                st_mut.halted = true;
                            }
                        }
                        finish_qubes_ep_nodata(&mut state.eps, n, res)
                    }
                };
                guard.disarm();
                out
            }
            QubesCtlWriteAction::SendClearHalt(addr) => {
                let mut guard = EpInFlightGuard {
                    usb: self,
                    n,
                    session_id,
                    active: true,
                };
                let res = self
                    .link
                    .control_cancellable(0x02, 1, 0, u16::from(addr), &[], 0, Some(cancel))
                    .map(|u| u.status)
                    .map_err(|e| submit_error_to_syscall(&self.name, e));
                let mut state = self.state.lock().unwrap();
                let out = match state.eps.get_mut(&n) {
                    None => Err(Error::new(EBADF)),
                    Some(st)
                        if st.abandoned_in_flight
                            || st.session_id != Some(session_id)
                            || st.ctl_owner != Some(id) =>
                    {
                        st.in_flight = false;
                        st.abandoned_in_flight = false;
                        st.in_flight_cancel = None;
                        st.if_state = EpIfState::Init;
                        if let Ok(status) = res {
                            st.halted = status != 0;
                            if status == 0 {
                                st.reset_epoch = st.reset_epoch.wrapping_add(1);
                            }
                        }
                        Err(Error::new(EBADF))
                    }
                    Some(_) => {
                        if let Some(st_mut) = state.eps.get_mut(&n) {
                            st_mut.in_flight_cancel = None;
                        }
                        finish_qubes_ep_reset(&mut state.eps, n, addr, res)
                    }
                };
                guard.disarm();
                out
            }
        }
    }

    fn read_ep_data(
        &self,
        id: usize,
        n: u8,
        session_id: u64,
        buf: &mut [u8],
        cancel: &Arc<UrbCancelHandle>,
    ) -> Result<usize> {
        let (ep, late_stall) = {
            let mut state = self.state.lock().unwrap();
            let config_epoch = state.config_epoch;
            let UsbState { endpoints, eps, .. } = &mut *state;
            let st = eps.get(&n).ok_or(Error::new(EBADF))?;
            if st.data_owner != Some(id) || st.session_id != Some(session_id) {
                return Err(Error::new(EBADF));
            }
            let ep = begin_qubes_ep_data_op(endpoints, eps, n, XhciEndpCtlDirection::In, buf.len())?;
            let late_stall = eps.get_mut(&n).map(|st_mut| {
                st_mut.in_flight_cancel = Some(Arc::clone(cancel));
                LateStallTag {
                    ep: n,
                    config_epoch,
                    reset_epoch: st_mut.reset_epoch,
                }
            });
            (ep, late_stall)
        };
        let mut guard = EpInFlightGuard {
            usb: self,
            n,
            session_id,
            active: true,
        };
        let outcome = submit_ep_transfer_cancellable(
            &self.name,
            &self.link,
            ep,
            XhciEndpCtlDirection::In,
            &[],
            buf.len(),
            Some(cancel),
            late_stall,
        );
        let mut state = self.state.lock().unwrap();
        let out = match state.eps.get_mut(&n) {
            None => Err(Error::new(EBADF)),
            Some(st)
                if st.abandoned_in_flight
                    || st.session_id != Some(session_id)
                    || st.data_owner != Some(id) =>
            {
                st.in_flight = false;
                st.abandoned_in_flight = false;
                st.in_flight_cancel = None;
                st.if_state = EpIfState::Init;
                if outcome.unlinked_stalled {
                    st.halted = true;
                } else if let Ok((status, _)) = outcome.res {
                    st.halted |= status.kind == PortTransferStatusKind::Stalled;
                }
                Err(Error::new(EBADF))
            }
            Some(_) => {
                if let Some(st_mut) = state.eps.get_mut(&n) {
                    st_mut.in_flight_cancel = None;
                    if outcome.unlinked_stalled {
                        st_mut.halted = true;
                    }
                }
                finish_qubes_ep_data_read(&mut state.eps, n, buf, outcome.res)
            }
        };
        guard.disarm();
        out
    }

    fn write_ep_data(
        &self,
        id: usize,
        n: u8,
        session_id: u64,
        buf: &[u8],
        cancel: &Arc<UrbCancelHandle>,
    ) -> Result<usize> {
        let (ep, late_stall) = {
            let mut state = self.state.lock().unwrap();
            let config_epoch = state.config_epoch;
            let UsbState { endpoints, eps, .. } = &mut *state;
            let st = eps.get(&n).ok_or(Error::new(EBADF))?;
            if st.data_owner != Some(id) || st.session_id != Some(session_id) {
                return Err(Error::new(EBADF));
            }
            let ep = begin_qubes_ep_data_op(endpoints, eps, n, XhciEndpCtlDirection::Out, buf.len())?;
            let late_stall = eps.get_mut(&n).map(|st_mut| {
                st_mut.in_flight_cancel = Some(Arc::clone(cancel));
                LateStallTag {
                    ep: n,
                    config_epoch,
                    reset_epoch: st_mut.reset_epoch,
                }
            });
            (ep, late_stall)
        };
        let mut guard = EpInFlightGuard {
            usb: self,
            n,
            session_id,
            active: true,
        };
        let outcome = submit_ep_transfer_cancellable(
            &self.name,
            &self.link,
            ep,
            XhciEndpCtlDirection::Out,
            buf,
            0,
            Some(cancel),
            late_stall,
        );
        let res = outcome.res.map(|(status, _)| status);
        let mut state = self.state.lock().unwrap();
        let out = match state.eps.get_mut(&n) {
            None => Err(Error::new(EBADF)),
            Some(st)
                if st.abandoned_in_flight
                    || st.session_id != Some(session_id)
                    || st.data_owner != Some(id) =>
            {
                st.in_flight = false;
                st.abandoned_in_flight = false;
                st.in_flight_cancel = None;
                st.if_state = EpIfState::Init;
                if outcome.unlinked_stalled {
                    st.halted = true;
                } else if let Ok(status) = res {
                    st.halted |= status.kind == PortTransferStatusKind::Stalled;
                }
                Err(Error::new(EBADF))
            }
            Some(_) => {
                if let Some(st_mut) = state.eps.get_mut(&n) {
                    st_mut.in_flight_cancel = None;
                    if outcome.unlinked_stalled {
                        st_mut.halted = true;
                    }
                }
                finish_qubes_ep_data_write(&mut state.eps, n, buf.len(), res)
            }
        };
        guard.disarm();
        out
    }
}

impl<W: Write> Usb<W> {
    fn scheme_root_handle(&self) -> Result<usize> {
        let mut state = self.state.lock().unwrap();
        Ok(Self::insert_handle(&mut state, Handle::Root))
    }

    #[cfg(test)]
    fn open_handle(&self, dirfd: usize, path: &str, uid: u32) -> Result<usize> {
        self.open_handle_for_caller(dirfd, path, uid, 0)
    }

    fn open_handle_for_caller(
        &self,
        dirfd: usize,
        path: &str,
        uid: u32,
        pid: usize,
    ) -> Result<usize> {
        if uid != 0 {
            return Err(Error::new(syscall::EACCES));
        }
        let path = path.trim_matches('/');
        let mut state = self.state.lock().unwrap();
        let rel = match state.handles.get(&dirfd).ok_or(Error::new(EBADF))? {
            Handle::Root if path.is_empty() => "".to_string(),
            Handle::Root => match path.split_once('/') {
                Some(("port1", rest)) => rest.to_string(),
                None if path == "port1" => ".".to_string(),
                _ => return Err(Error::new(ENOENT)),
            },
            Handle::Port => {
                if path.is_empty() {
                    ".".to_string()
                } else {
                    path.to_string()
                }
            }
            _ => return Err(Error::new(syscall::ENOTDIR)),
        };
        let h = match rel.as_str() {
            "" => Handle::Root,
            "." => Handle::Port,
            "descriptors" => Handle::Desc(Arc::clone(&self.desc_json)),
            "state" => Handle::State(if state.configured_cfg.is_some() {
                b"configured"
            } else {
                b"addressed"
            }),
            "request" => Handle::Req(ReqSlot::default()),
            "configure" => Handle::Configure(ConfigureSlot::default()),
            "attach" | "detach" => Handle::Attach,
            "endpoints" => {
                let list: String = state.endpoints.keys().map(|n| format!("{n}\n")).collect();
                Handle::Endpoints(Arc::from(list.into_bytes()))
            }
            other => {
                let mut p = other.split('/');
                match (
                    p.next(),
                    p.next().and_then(|n| n.parse::<u8>().ok()),
                    p.next(),
                    p.next(),
                ) {
                    (Some("endpoints"), Some(n), Some("ctl"), None) => {
                        let UsbState {
                            endpoints,
                            eps,
                            handles,
                            next,
                            ..
                        } = &mut *state;
                        endpoints.get(&n).ok_or(Error::new(ENOENT))?;
                        let st = eps.entry(n).or_default();
                        let owner = (dirfd, pid);
                        if st.in_flight
                            || st.ctl_owner.is_some()
                            || st.ctl_opened_in_session
                            || (st.session_id.is_some() && st.session_owner != Some(owner))
                        {
                            return Err(Error::new(EBUSY));
                        }
                        let session_id = match st.session_id {
                            Some(existing) => existing,
                            None => {
                                st.next_session_id += 1;
                                let next_id = st.next_session_id;
                                st.session_id = Some(next_id);
                                st.session_owner = Some(owner);
                                st.if_state = EpIfState::Init;
                                st.abandoned_in_flight = false;
                                next_id
                            }
                        };
                        *next += 1;
                        let id = *next;
                        st.ctl_opened_in_session = true;
                        st.ctl_owner = Some(id);
                        handles.insert(id, Handle::EpCtl { ep: n, session_id });
                        return Ok(id);
                    }
                    (Some("endpoints"), Some(n), Some("data"), None) => {
                        let UsbState {
                            endpoints,
                            eps,
                            handles,
                            next,
                            ..
                        } = &mut *state;
                        endpoints.get(&n).ok_or(Error::new(ENOENT))?;
                        let st = eps.entry(n).or_default();
                        let owner = (dirfd, pid);
                        if st.in_flight
                            || st.data_owner.is_some()
                            || st.data_opened_in_session
                            || (st.session_id.is_some() && st.session_owner != Some(owner))
                        {
                            return Err(Error::new(EBUSY));
                        }
                        let session_id = match st.session_id {
                            Some(existing) => existing,
                            None => {
                                st.next_session_id += 1;
                                let next_id = st.next_session_id;
                                st.session_id = Some(next_id);
                                st.session_owner = Some(owner);
                                st.if_state = EpIfState::Init;
                                st.abandoned_in_flight = false;
                                next_id
                            }
                        };
                        *next += 1;
                        let id = *next;
                        st.data_opened_in_session = true;
                        st.data_owner = Some(id);
                        handles.insert(id, Handle::EpData { ep: n, session_id });
                        return Ok(id);
                    }
                    _ => return Err(Error::new(ENOENT)),
                }
            }
        };
        Ok(Self::insert_handle(&mut state, h))
    }

    #[cfg(test)]
    fn read_handle(&self, id: usize, buf: &mut [u8], offset: u64) -> Result<usize> {
        let cancel = Arc::new(UrbCancelHandle::new());
        self.read_handle_cancellable(id, buf, offset, &cancel)
    }

    fn read_handle_cancellable(
        &self,
        id: usize,
        buf: &mut [u8],
        offset: u64,
        cancel: &Arc<UrbCancelHandle>,
    ) -> Result<usize> {
        enum ReadTarget {
            Shared(Arc<[u8]>),
            StaticSlice(&'static [u8]),
            RawReq,
            EpCtl { ep: u8, session_id: u64 },
            EpData { ep: u8, session_id: u64 },
        }
        let target = {
            let state = self.state.lock().unwrap();
            match state.handles.get(&id).ok_or(Error::new(EBADF))? {
                Handle::Desc(b) | Handle::Endpoints(b) => ReadTarget::Shared(Arc::clone(b)),
                &Handle::State(b) => ReadTarget::StaticSlice(b),
                Handle::Req(_) => ReadTarget::RawReq,
                &Handle::EpCtl { ep, session_id } => ReadTarget::EpCtl { ep, session_id },
                &Handle::EpData { ep, session_id } => ReadTarget::EpData { ep, session_id },
                _ => return Err(Error::new(EBADF)),
            }
        };
        let Ok(offset) = usize::try_from(offset) else {
            return match target {
                ReadTarget::Shared(_) | ReadTarget::StaticSlice(_) => Ok(0),
                _ => Err(Error::new(EBADF)),
            };
        };
        let copy = |src: &[u8], buf: &mut [u8]| {
            let src = src.get(offset..).unwrap_or(&[]);
            let n = src.len().min(buf.len());
            buf[..n].copy_from_slice(&src[..n]);
            n
        };
        match target {
            ReadTarget::Shared(b) => Ok(copy(&b, buf)),
            ReadTarget::StaticSlice(b) => Ok(copy(b, buf)),
            ReadTarget::RawReq => self.read_raw_req(id, buf, cancel),
            ReadTarget::EpCtl { ep, session_id } => {
                let mut state = self.state.lock().unwrap();
                let UsbState { endpoints, eps, .. } = &mut *state;
                let st = eps.get(&ep).ok_or(Error::new(EBADF))?;
                if st.ctl_owner != Some(id) || st.session_id != Some(session_id) {
                    return Err(Error::new(EBADF));
                }
                apply_qubes_ep_ctl_read(endpoints, eps, ep, buf)
            }
            ReadTarget::EpData { ep, session_id } => {
                self.read_ep_data(id, ep, session_id, buf, cancel)
            }
        }
    }

    fn fstat_handle(&self, id: usize, stat: &mut Stat) -> Result<()> {
        let state = self.state.lock().unwrap();
        let (mode, size) = match state.handles.get(&id).ok_or(Error::new(EBADF))? {
            Handle::Root | Handle::Port => (MODE_DIR, 0),
            Handle::Desc(b) | Handle::Endpoints(b) => (MODE_FILE, b.len()),
            &Handle::State(b) => (MODE_FILE, b.len()),
            _ => (MODE_FILE, 0),
        };
        stat.st_mode = mode | 0o600;
        stat.st_size = size as u64;
        Ok(())
    }

    #[cfg(test)]
    fn write_handle(&self, id: usize, buf: &[u8]) -> Result<usize> {
        let cancel = Arc::new(UrbCancelHandle::new());
        self.write_handle_cancellable(id, buf, &cancel)
    }

    fn write_handle_cancellable(
        &self,
        id: usize,
        buf: &[u8],
        cancel: &Arc<UrbCancelHandle>,
    ) -> Result<usize> {
        enum WriteTarget {
            Configure,
            Attach,
            RawReq,
            EpCtl { ep: u8, session_id: u64 },
            EpData { ep: u8, session_id: u64 },
        }
        let target = {
            let state = self.state.lock().unwrap();
            match state.handles.get(&id).ok_or(Error::new(EBADF))? {
                Handle::Configure(_) => WriteTarget::Configure,
                Handle::Attach => WriteTarget::Attach,
                Handle::Req(_) => WriteTarget::RawReq,
                &Handle::EpCtl { ep, session_id } => WriteTarget::EpCtl { ep, session_id },
                &Handle::EpData { ep, session_id } => WriteTarget::EpData { ep, session_id },
                _ => return Err(Error::new(EBADF)),
            }
        };
        match target {
            WriteTarget::Configure => {
                let req: ConfigureEndpointsReq =
                    serde_json::from_slice(buf).map_err(|_| Error::new(EINVAL))?;
                self.write_configure(id, &req, cancel)?;
                Ok(buf.len())
            }
            WriteTarget::Attach => Ok(buf.len()),
            WriteTarget::RawReq => self.write_raw_req(id, buf, cancel),
            WriteTarget::EpCtl { ep, session_id } => {
                let req: XhciEndpCtlReq =
                    serde_json::from_slice(buf).map_err(|_| Error::new(EINVAL))?;
                self.write_ep_ctl(id, ep, session_id, req, cancel)?;
                Ok(buf.len())
            }
            WriteTarget::EpData { ep, session_id } => {
                self.write_ep_data(id, ep, session_id, buf, cancel)
            }
        }
    }

    fn close_handle(&self, id: usize) {
        let cancel_to_send = {
            let mut state = self.state.lock().unwrap();
            let removed = state.handles.remove(&id);
            let mut cancel: Option<Arc<UrbCancelHandle>> = None;
            match removed {
                Some(Handle::EpCtl { ep, session_id }) => {
                    if let Some(st) = state.eps.get_mut(&ep) {
                        if st.session_id == Some(session_id) && st.ctl_owner == Some(id) {
                            st.ctl_owner = None;
                            if st.in_flight {
                                st.abandoned_in_flight = true;
                                cancel = st.in_flight_cancel.clone();
                            } else {
                                st.if_state = EpIfState::Init;
                            }
                            if st.data_owner.is_none() {
                                st.session_id = None;
                                st.session_owner = None;
                                st.ctl_opened_in_session = false;
                                st.data_opened_in_session = false;
                            }
                        }
                    }
                }
                Some(Handle::EpData { ep, session_id }) => {
                    if let Some(st) = state.eps.get_mut(&ep) {
                        if st.session_id == Some(session_id) && st.data_owner == Some(id) {
                            st.data_owner = None;
                            if st.in_flight {
                                st.abandoned_in_flight = true;
                                cancel = st.in_flight_cancel.clone();
                            } else if matches!(st.if_state, EpIfState::WaitingForDataPipe { .. }) {
                                st.if_state = EpIfState::Init;
                            }
                            if st.ctl_owner.is_none() {
                                if !st.in_flight {
                                    st.if_state = EpIfState::Init;
                                }
                                st.session_id = None;
                                st.session_owner = None;
                                st.ctl_opened_in_session = false;
                                st.data_opened_in_session = false;
                            }
                        }
                    }
                }
                Some(Handle::Req(slot)) => {
                    if slot.in_flight {
                        cancel = slot.in_flight_cancel;
                    }
                }
                Some(Handle::Configure(slot)) => {
                    if slot.in_flight {
                        cancel = slot.in_flight_cancel;
                    }
                }
                _ => {}
            }
            cancel
        };
        if let Some(cancel) = cancel_to_send {
            self.link.cancel_urb(&cancel);
        }
    }
}

impl<W: Write> SchemeSync for UsbScheme<W> {
    fn scheme_root(&mut self) -> Result<usize> {
        self.0.scheme_root_handle()
    }

    fn openat(
        &mut self,
        dirfd: usize,
        path: &str,
        _flags: usize,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        Ok(OpenResult::ThisScheme {
            number: self
                .0
                .open_handle_for_caller(dirfd, path, ctx.uid, ctx.pid)?,
            flags: NewFdFlags::POSITIONED,
        })
    }

    fn fstat(&mut self, id: usize, stat: &mut Stat, _ctx: &CallerCtx) -> Result<()> {
        self.0.fstat_handle(id, stat)
    }

    fn fpath(&mut self, id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        let _ = id;
        FpathWriter::with(buf, &self.0.name, |_| Ok(()))
    }

    fn read(
        &mut self,
        id: usize,
        buf: &mut [u8],
        offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        self.0.read_handle_cancellable(id, buf, offset, &self.1)
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        _offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        self.0.write_handle_cancellable(id, buf, &self.1)
    }

    fn on_close(&mut self, id: usize) {
        self.0.close_handle(id);
    }
}

const MAX_SCHEME_WORKERS: usize = 64;

struct PoolState {
    queue: VecDeque<Box<dyn FnOnce() + Send>>,
    idle_workers: usize,
    total_workers: usize,
    closed: bool,
}

type WorkerSpawner = Arc<dyn Fn(Box<dyn FnOnce() + Send>) -> io::Result<()> + Send + Sync>;

struct RequestPool {
    shared: Arc<(Mutex<PoolState>, Condvar)>,
    spawner: WorkerSpawner,
    max_workers: usize,
}

impl RequestPool {
    fn new() -> Self {
        Self::with_spawner(Arc::new(|run| {
            std::thread::Builder::new().spawn(run).map(|_| ())
        }))
    }

    fn with_spawner(spawner: WorkerSpawner) -> Self {
        Self::with_max_workers(MAX_SCHEME_WORKERS, spawner)
    }

    fn with_max_workers(max_workers: usize, spawner: WorkerSpawner) -> Self {
        Self {
            shared: Arc::new((
                Mutex::new(PoolState {
                    queue: VecDeque::new(),
                    idle_workers: 0,
                    total_workers: 0,
                    closed: false,
                }),
                Condvar::new(),
            )),
            spawner,
            max_workers,
        }
    }

    fn try_dispatch<T: Send + 'static>(
        &self,
        item: T,
        handler: impl FnOnce(T) + Send + 'static,
    ) -> std::result::Result<(), T> {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap();
        if st.queue.len() + 1 > st.idle_workers {
            if st.total_workers >= self.max_workers {
                return Err(item);
            }
            st.total_workers += 1;
            let shared = Arc::clone(&self.shared);
            drop(st);
            let worker_loop: Box<dyn FnOnce() + Send> = Box::new(move || {
                let (lock, cv) = &*shared;
                loop {
                    let job = {
                        let mut st = lock.lock().unwrap();
                        loop {
                            if let Some(job) = st.queue.pop_front() {
                                break Some(job);
                            }
                            if st.closed {
                                st.total_workers -= 1;
                                cv.notify_all();
                                break None;
                            }
                            st.idle_workers += 1;
                            st = cv.wait(st).unwrap();
                            st.idle_workers -= 1;
                        }
                    };
                    let Some(job) = job else {
                        break;
                    };
                    job();
                }
            });
            if let Err(err) = (self.spawner)(worker_loop) {
                log(&format!("request worker spawn failed: {err}"));
                let mut st = lock.lock().unwrap();
                st.total_workers = st.total_workers.saturating_sub(1);
                if st.idle_workers > 0 {
                    cv.notify_one();
                }
                return Err(item);
            }
            st = lock.lock().unwrap();
        }
        st.queue.push_back(Box::new(move || handler(item)));
        if st.idle_workers > 0 {
            if st.queue.len() > 1 {
                cv.notify_all();
            } else {
                cv.notify_one();
            }
        }
        Ok(())
    }
}

impl Drop for RequestPool {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap();
        st.closed = true;
        cv.notify_all();
    }
}

/// The class driver xhcid would start for this interface (its drivers.toml).
fn driver_for(scheme: &str, iface: &IfDesc) -> Option<Vec<String>> {
    match (iface.class, iface.sub_class, iface.protocol) {
        (8, 6, 0x50) => Some(vec![
            "usbscsid".into(),
            scheme.into(),
            "1".into(),
            iface.protocol.to_string(),
        ]),
        (3, _, _) => Some(vec![
            "usbhidd".into(),
            scheme.into(),
            "1".into(),
            iface.number.to_string(),
        ]),
        _ => None,
    }
}

fn find_program(name: &str) -> Option<String> {
    [
        "/usr/lib/drivers",
        "/usr/bin",
        "/scheme/initfs/lib/drivers",
        "/scheme/initfs/bin",
    ]
    .iter()
    .map(|d| format!("{d}/{name}"))
    .find(|p| std::path::Path::new(p).exists())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DriverLogOutcome {
    Redirected,
    NullFallback,
}

fn configure_driver_stdio_with<FOpen, FClone>(
    cmd: &mut Command,
    open_log: FOpen,
    clone_log: FClone,
) -> DriverLogOutcome
where
    FOpen: FnOnce() -> io::Result<File>,
    FClone: FnOnce(&File) -> io::Result<File>,
{
    // Never inherit importer stdout/stderr: fd 1 carries binary USB/IP traffic.
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Ok(f) = open_log() {
        if let Ok(f2) = clone_log(&f) {
            cmd.stdout(Stdio::from(f)).stderr(Stdio::from(f2));
            return DriverLogOutcome::Redirected;
        }
    }
    DriverLogOutcome::NullFallback
}

fn configure_driver_stdio(cmd: &mut Command) -> DriverLogOutcome {
    configure_driver_stdio_with(
        cmd,
        || OpenOptions::new().create(true).write(true).open(DRIVER_LOG),
        |f| f.try_clone(),
    )
}

static STATE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn state_temp_path(target: &Path) -> PathBuf {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let base = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("state");
    let seq = STATE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".{base}.tmp.{}.{seq}", std::process::id()))
}

fn write_state_file_atomic_with<W, FCreate, FRename>(
    target: &Path,
    content: &str,
    create_tmp: FCreate,
    rename_tmp: FRename,
) -> io::Result<()>
where
    W: Write,
    FCreate: FnOnce(&Path) -> io::Result<W>,
    FRename: FnOnce(&Path, &Path) -> io::Result<()>,
{
    let tmp_path = state_temp_path(target);
    let mut tmp = create_tmp(&tmp_path)?;
    if let Err(e) = tmp.write_all(content.as_bytes()).and_then(|()| tmp.flush()) {
        drop(tmp);
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    drop(tmp);
    if let Err(e) = rename_tmp(&tmp_path, target) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

fn write_state_file_atomic(target: &Path, content: &str) -> io::Result<()> {
    write_state_file_atomic_with(
        target,
        content,
        |p| OpenOptions::new().write(true).create_new(true).open(p),
        |src, dst| std::fs::rename(src, dst),
    )
}

fn validate_startup_config(desc: &DevDesc) -> std::result::Result<&ConfDesc, String> {
    if desc.kind != 1 {
        return Err(format!("invalid device descriptor type {}", desc.kind));
    }
    let Some(conf) = desc.config_descs.first() else {
        return Err("device exposes no configuration descriptors".to_string());
    };
    let req = ConfigureEndpointsReq {
        config_desc: conf.configuration_value,
        interface_desc: None,
        alternate_setting: None,
        hub_ports: None,
    };
    plan_qubes_config(desc, &req)
        .map_err(|e| format!("invalid startup configuration {}: {e}", conf.configuration_value))?;
    Ok(conf)
}

fn startup_driver_interfaces(desc: &DevDesc) -> std::result::Result<(u8, Vec<&IfDesc>), String> {
    let conf = validate_startup_config(desc)?;
    let ifaces = conf
        .interface_descs
        .iter()
        .filter(|i| i.alternate_setting == 0)
        .collect();
    Ok((conf.configuration_value, ifaces))
}

fn prepare_and_register_startup<FReg>(
    desc: &DevDesc,
    register_scheme: FReg,
) -> std::result::Result<(u8, Vec<&IfDesc>), String>
where
    FReg: FnOnce() -> std::result::Result<(), String>,
{
    let startup = startup_driver_interfaces(desc)?;
    register_scheme()?;
    Ok(startup)
}

fn spawn_fallible_thread(name: &str, f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(f)
        .map(|_| ())
}

fn start_reader_thread_with<FSpawn>(
    spawn_thread: FSpawn,
    f: impl FnOnce() + Send + 'static,
) -> std::result::Result<(), String>
where
    FSpawn: FnOnce(&str, Box<dyn FnOnce() + Send + 'static>) -> io::Result<()>,
{
    spawn_thread("usbip-reader", Box::new(f))
        .map_err(|e| format!("starting USB/IP reader thread: {e}"))
}

fn spawn_driver_with_monitor<C, FSpawnChild, FSpawnThread>(
    lifecycle: &ImporterLifecycle<C>,
    driver_name: &str,
    spawn_child: FSpawnChild,
    spawn_monitor: FSpawnThread,
) -> std::result::Result<bool, String>
where
    C: DriverProcess,
    FSpawnChild: FnOnce() -> io::Result<C>,
    FSpawnThread: FnOnce() -> io::Result<()>,
{
    let permit = lifecycle.begin_driver_spawn()?;
    match spawn_child() {
        Ok(child) => {
            permit.register(child)?;
            spawn_monitor().map_err(|e| {
                format!("starting readiness monitor thread for {driver_name}: {e}")
            })?;
            Ok(true)
        }
        Err(e) => {
            drop(permit);
            log(&format!("starting {driver_name}: {e}"));
            Ok(false)
        }
    }
}

fn fail(state: &str, msg: &str) -> ! {
    log(msg);
    let _ = write_state_file_atomic(Path::new(state), &format!("error {msg}\n"));
    std::process::exit(1);
}

fn main() {
    common::setup_logging(
        "xen",
        "qubes-usb-import",
        "qubes-usb-import",
        common::output_level(),
        common::file_level(),
    );
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 4 {
        log::error!("usage: qubes-usb-import STATEFILE BACKEND DEVICEID");
        std::process::exit(2);
    }
    let (state, backend, busid) = (&args[1], &args[2], &args[3]);
    // stdin and stdout are the link; nothing else may write to stdout.
    let mut r = unsafe { File::from_raw_fd(0) };
    let w = unsafe { File::from_raw_fd(1) };
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    while line.len() < 200 {
        match r.read(&mut b) {
            Ok(1) if b[0] == b'\n' => break,
            Ok(1) => line.push(b[0]),
            _ => fail(state, &format!("no device information from {backend} (is the device there, and qubes-usb-proxy in {backend}?)")),
        }
    }
    let line = String::from_utf8_lossy(&line).to_string();
    let mut f = line.split_whitespace();
    let (Some(devid), Some(speed_raw)) =
        (f.next().and_then(|d| d.parse::<u32>().ok()), f.next())
    else {
        fail(
            state,
            &format!("bad device information from {backend}: {line:?}"),
        );
    };
    let usb_speed = match UsbSpeed::parse(speed_raw) {
        Ok(s) => s,
        Err(why) => fail(state, &format!("{why} from {backend}: {line:?}")),
    };
    log(&format!(
        "{backend} {busid}: devid {devid:#x}, speed {} Mb/s ({usb_speed:?})",
        shown(speed_raw)
    ));
    let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
    let lifecycle = Arc::new(ImporterLifecycle::new(
        Arc::clone(&in_flight),
        state.clone(),
    ));
    let link = Arc::new(Link::new(w, devid, usb_speed, Arc::clone(&in_flight)));
    {
        let lc = Arc::clone(&lifecycle);
        link.arm_detach_on_failure(Arc::new(move |why| lc.terminate_and_exit(why)));
    }
    if let Err(why) = {
        let in_flight = Arc::clone(&in_flight);
        let lc = Arc::clone(&lifecycle);
        start_reader_thread_with(
            |tname, job| spawn_fallible_thread(tname, job),
            move || reader(r, in_flight, lc),
        )
    } {
        lifecycle.terminate_and_exit(&why);
    }
    let desc = match enumerate(&link) {
        Ok(d) => d,
        Err(e) => lifecycle.terminate_and_exit(&format!("reading the device's descriptors: {e}")),
    };
    log(&format!(
        "{:04x}:{:04x} {} {}, {} configuration(s)",
        desc.vendor,
        desc.product,
        desc.manufacturer_str.as_deref().unwrap_or("?"),
        desc.product_str.as_deref().unwrap_or("?"),
        desc.config_descs.len()
    ));
    let clean = |s: &str| {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect::<String>()
    };
    // Redox keeps a scheme's name after its daemon ends, so a device attached again gets
    // the next free name: usb.qubes-sys-usb-2-1, then usb.qubes-sys-usb-2-1.2, ...
    let base = format!("usb.qubes-{}-{}", clean(backend), clean(busid));
    // (A dead scheme still lists but can't be opened: go by the listing.)
    let taken: Vec<String> = std::fs::read_dir("/scheme")
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    let name = (1..)
        .map(|n| {
            if n == 1 {
                base.clone()
            } else {
                format!("{base}.{n}")
            }
        })
        .find(|n| !taken.contains(n))
        .unwrap();
    let desc_json = match serde_json::to_vec(&desc) {
        Ok(j) => j,
        Err(e) => lifecycle.terminate_and_exit(&format!("descriptors to JSON: {e}")),
    };
    log(&format!("descriptors: {} bytes of JSON", desc_json.len()));
    if let Err(why) = validate_startup_config(&desc) {
        lifecycle.terminate_and_exit(&why);
    }
    let usb = Arc::new(Usb::new(name.clone(), link, desc, desc_json));
    let socket = Arc::new(
        Socket::create()
            .unwrap_or_else(|e| lifecycle.terminate_and_exit(&format!("scheme socket: {e}"))),
    );
    let mut started = Vec::new();
    let (config_value, ifaces) = match prepare_and_register_startup(&usb.desc, || {
        register_sync_scheme(
            &socket,
            &name,
            &mut UsbScheme(Arc::clone(&usb), Arc::new(UrbCancelHandle::new())),
        )
        .map_err(|e| format!("register scheme {name}: {e}"))
    }) {
        Ok(v) => v,
        Err(why) => lifecycle.terminate_and_exit(&why),
    };
    for iface in ifaces {
        let Some(cmd) = driver_for(&name, iface) else {
            log(&format!(
                "interface {} class {}.{}.{}: no Redox driver",
                iface.number, iface.class, iface.sub_class, iface.protocol
            ));
            continue;
        };
        let Some(prog) = find_program(&cmd[0]) else {
            log(&format!(
                "interface {}: {} is not installed",
                iface.number, cmd[0]
            ));
            continue;
        };
        // As xhcid's drivers are started, through Redox's daemon framework: the driver
        // gets a readiness pipe (INIT_NOTIFY). Its readiness is awaited in a thread,
        // since the driver needs this scheme's answers before it is ready.
        let mut c = Command::new(&prog);
        c.args(&cmd[1..])
            .env(ENV_XHCID_CONFIG_VALUE, config_value.to_string())
            .env(ENV_XHCID_INTERFACE_NUM, iface.number.to_string())
            .env(
                ENV_XHCID_ALTERNATE_SETTING,
                iface.alternate_setting.to_string(),
            );
        configure_driver_stdio(&mut c);
        let (ready_r, ready_w) = match io::pipe() {
            Ok(p) => p,
            Err(e) => {
                log(&format!("pipe for {prog}: {e}"));
                continue;
            }
        };
        let fd = ready_w.as_raw_fd();
        c.env("INIT_NOTIFY", fd.to_string());
        unsafe {
            c.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let driver_name = cmd[0].clone();
        let mut ready_w = Some(ready_w);
        let mut ready_r = Some(ready_r);
        match spawn_driver_with_monitor(
            &lifecycle,
            &prog,
            || {
                let child = c.spawn()?;
                drop(ready_w.take());
                Ok(child)
            },
            || {
                let mut rr = ready_r.take().unwrap();
                let monitor_name = driver_name.clone();
                spawn_fallible_thread(&format!("{driver_name}-ready"), move || {
                    let mut b = [0u8; 1];
                    match rr.read_exact(&mut b) {
                        Ok(()) => log(&format!("{monitor_name}: ready")),
                        Err(_) => log(&format!("{monitor_name}: ended without becoming ready")),
                    }
                })
            },
        ) {
            Ok(true) => started.push(driver_name),
            Ok(false) => continue,
            Err(why) => lifecycle.terminate_and_exit(&why),
        }
    }
    let summary = format!(
        "{name} {:04x}:{:04x} {} drivers: {}",
        usb.desc.vendor,
        usb.desc.product,
        usb.desc
            .product_str
            .as_deref()
            .unwrap_or("?")
            .replace(' ', "_"),
        if started.is_empty() {
            "none".to_string()
        } else {
            started.join(",")
        }
    );
    if let Err(why) = lifecycle.publish_ready(&summary) {
        lifecycle.terminate_and_exit(&why);
    }
    struct CallCancelGuard {
        active: Arc<ActiveCancelRegistry<Id>>,
        id: Id,
        handle: Arc<UrbCancelHandle>,
    }
    impl Drop for CallCancelGuard {
        fn drop(&mut self) {
            self.active.remove_if_same(self.id, &self.handle);
        }
    }

    let write_lock = Arc::new(Mutex::new(()));
    let active_cancels = Arc::new(ActiveCancelRegistry::<Id>::default());
    let pool = RequestPool::new();
    loop {
        let request = match socket.next_request(SignalBehavior::Interrupt) {
            Ok(Some(req)) => req,
            Ok(None) => break,
            Err(err) if err.errno == syscall::EINTR => continue,
            Err(_) => break,
        };
        match request.kind() {
            RequestKind::Call(call_req) => {
                let req_id = call_req.request_id();
                let cancel = active_cancels.register(req_id);
                let usb = Arc::clone(&usb);
                let socket_w = Arc::clone(&socket);
                let write_lock_w = Arc::clone(&write_lock);
                let active_cancels_w = Arc::clone(&active_cancels);
                let cancel_dispatch = Arc::clone(&cancel);
                if let Err(call_req) = pool.try_dispatch(call_req, move |call_req| {
                    let cancel_guard = CallCancelGuard {
                        active: active_cancels_w,
                        id: req_id,
                        handle: Arc::clone(&cancel_dispatch),
                    };
                    let mut scheme = UsbScheme(usb, cancel_dispatch);
                    let mut state = SchemeState::new();
                    let resp = call_req.handle_sync(&mut scheme, &mut state);
                    drop(cancel_guard);
                    let _w = write_lock_w.lock().unwrap();
                    let _ = socket_w.write_response(resp, SignalBehavior::Restart);
                }) {
                    active_cancels.remove_if_same(req_id, &cancel);
                    let resp = Response::err(EAGAIN, call_req);
                    let _w = write_lock.lock().unwrap();
                    let _ = socket.write_response(resp, SignalBehavior::Restart);
                }
            }
            RequestKind::OnClose { id } => {
                usb.close_handle(id);
            }
            RequestKind::SendFd(req) => {
                let resp = Response::new(Err(Error::new(EOPNOTSUPP)), req);
                let _w = write_lock.lock().unwrap();
                let _ = socket.write_response(resp, SignalBehavior::Restart);
            }
            RequestKind::RecvFd(req) => {
                let resp = Response::open_dup_like(Err(Error::new(EOPNOTSUPP)), req);
                let _w = write_lock.lock().unwrap();
                let _ = socket.write_response(resp, SignalBehavior::Restart);
            }
            RequestKind::Cancellation(cancel_req) => {
                if let Some(cancel) = active_cancels.lookup(cancel_req.id) {
                    usb.link.cancel_urb(&cancel);
                }
            }
            RequestKind::OnDetach { .. }
            | RequestKind::MsyncMsg
            | RequestKind::MunmapMsg
            | RequestKind::MmapMsg => {}
        }
    }
    lifecycle.terminate_and_exit("scheme socket closed");
}

#[cfg(test)]
mod tests {
    use super::*;

    // device text reaches logs without control characters.
    #[test]
    fn shown_replaces_control_characters_only() {
        assert_eq!(shown("SanDisk\n\x1b[31mfake ok\r"), "SanDisk??[31mfake ok?");
        assert_eq!(shown("Clé USB ü"), "Clé USB ü");
        assert_eq!(shown(""), "");
        assert_eq!(shown("\t\0"), "??");
    }

    #[test]
    fn qubes_configure_preserves_flat_numbering_idempotency_and_failure_isolation() {
        let mk_ep = |address: u8, attributes: u8| EndpDesc {
            kind: 5,
            address,
            attributes,
            max_packet_size: if attributes == 2 { 512 } else { 8 },
            interval: if attributes == 2 { 0 } else { 10 },
            ssc: None,
            sspc: None,
        };
        let mk_iface = |num: u8, alt: u8, class: u8, sub_class: u8, protocol: u8, eps: &[EndpDesc]| IfDesc {
            kind: 4,
            number: num,
            alternate_setting: alt,
            class,
            sub_class,
            protocol,
            interface_str: None,
            endpoints: SmallVec::from_slice(eps),
            unknown_descs: SmallVec::new(),
        };

        // Composite device matching v33 fixture:
        // #1 = iface 0 alt 1 ep 0x82 (inactive)
        // #2 = iface 0 alt 0 ep 0x81 (HID)
        // #3 = iface 1 alt 0 ep 0x83 (BOT IN)
        // #4 = iface 1 alt 0 ep 0x04 (BOT OUT)
        let dev = DevDesc {
            kind: 1,
            usb: 0x0200,
            class: 0,
            sub_class: 0,
            protocol: 0,
            packet_size: 64,
            vendor: 0x1234,
            product: 0x5678,
            release: 0x0100,
            manufacturer_str: None,
            product_str: None,
            serial_str: None,
            config_descs: smallvec::smallvec![ConfDesc {
                kind: 2,
                configuration_value: 1,
                configuration: None,
                attributes: 0x80,
                max_power: 50,
                interface_descs: smallvec::smallvec![
                    mk_iface(0, 1, 3, 1, 1, &[mk_ep(0x82, 3)]),
                    mk_iface(0, 0, 3, 1, 1, &[mk_ep(0x81, 3)]),
                    mk_iface(1, 0, 8, 6, 0x50, &[mk_ep(0x83, 2), mk_ep(0x04, 2)]),
                ],
                unknown_descs: SmallVec::new(),
            }],
        };

        let mut configured_cfg = None;
        let mut configured_alts = Vec::new();
        let mut endpoints = BTreeMap::new();
        let mut eps = BTreeMap::new();
        let mut ctrl_calls = Vec::new();

        // 1. HID configures (cfg=1, if=0, alt=0): sends SET_CONFIGURATION(1) + SET_INTERFACE(0, 0)
        //    and populates {2: 0x81, 3: 0x83, 4: 0x04} while omitting inactive #1.
        apply_qubes_configure(
            &dev,
            &mut configured_cfg,
            &mut configured_alts,
            &mut endpoints,
            &mut eps,
            &ConfigureEndpointsReq {
                config_desc: 1,
                interface_desc: Some(0),
                alternate_setting: Some(0),
                hub_ports: None,
            },
            |ty, req, val, idx| {
                ctrl_calls.push((ty, req, val, idx));
                Ok(0)
            },
        )
        .unwrap();
        assert_eq!(ctrl_calls, vec![(0x00, 9, 1, 0), (0x01, 11, 0, 0)]);
        assert_eq!(configured_cfg, Some(1));
        assert_eq!(configured_alts, vec![(0, 0), (1, 0)]);
        assert_eq!(endpoints.get(&1), None);
        assert_eq!(endpoints.get(&2).map(|e| e.address), Some(0x81));
        assert_eq!(endpoints.get(&3).map(|e| e.address), Some(0x83));
        assert_eq!(endpoints.get(&4).map(|e| e.address), Some(0x04));

        // 2. Storage configures (cfg=1, if=1, alt=0): idempotent Ok(()), zero USB transfers,
        //    preserves {2, 3, 4}.
        ctrl_calls.clear();
        apply_qubes_configure(
            &dev,
            &mut configured_cfg,
            &mut configured_alts,
            &mut endpoints,
            &mut eps,
            &ConfigureEndpointsReq {
                config_desc: 1,
                interface_desc: Some(1),
                alternate_setting: Some(0),
                hub_ports: None,
            },
            |_, _, _, _| unreachable!("identical composite configure must be idempotent"),
        )
        .unwrap();
        assert!(ctrl_calls.is_empty());
        assert_eq!(endpoints.len(), 3);

        // 3. Conflicting alternate (cfg=1, if=0, alt=1) returns EBUSY without changing state or URBs.
        assert_eq!(
            apply_qubes_configure(
                &dev,
                &mut configured_cfg,
                &mut configured_alts,
                &mut endpoints,
                &mut eps,
                &ConfigureEndpointsReq {
                    config_desc: 1,
                    interface_desc: Some(0),
                    alternate_setting: Some(1),
                    hub_ports: None,
                },
                |_, _, _, _| unreachable!("conflicting configure must fail before USB transfers"),
            ),
            Err(Error::new(EBUSY))
        );
        assert_eq!(configured_alts, vec![(0, 0), (1, 0)]);
        assert_eq!(endpoints.get(&2).map(|e| e.address), Some(0x81));

        // 4. Failed SET_CONFIGURATION or SET_INTERFACE leaves device unconfigured with no stale endpoints.
        for fail_step in [0usize, 1usize] {
            let mut f_cfg = None;
            let mut f_alts = Vec::new();
            let mut f_eps_map = BTreeMap::new();
            let mut f_eps_st = BTreeMap::new();
            let mut step = 0usize;
            let res = apply_qubes_configure(
                &dev,
                &mut f_cfg,
                &mut f_alts,
                &mut f_eps_map,
                &mut f_eps_st,
                &ConfigureEndpointsReq {
                    config_desc: 1,
                    interface_desc: Some(0),
                    alternate_setting: Some(0),
                    hub_ports: None,
                },
                |_, _, _, _| {
                    let cur = step;
                    step += 1;
                    if cur == fail_step {
                        Ok(EPIPE)
                    } else {
                        Ok(0)
                    }
                },
            );
            assert_eq!(res, Err(Error::new(EIO)));
            assert_eq!(f_cfg, None);
            assert!(f_alts.is_empty());
            assert!(f_eps_map.is_empty());
        }
    }

    #[test]
    fn qubes_ep_reset_and_raw_requests_enforce_halt_status_and_restrictions() {
        let ep3 = EndpDesc {
            kind: 5,
            address: 0x83,
            attributes: 2,
            max_packet_size: 512,
            interval: 0,
            ssc: None,
            sspc: None,
        };
        let endpoints: BTreeMap<u8, EndpDesc> = std::iter::once((3u8, ep3)).collect();
        let mut eps = BTreeMap::new();
        eps.insert(
            3,
            EpState {
                if_state: EpIfState::WaitingForDataPipe {
                    direction: XhciEndpCtlDirection::In,
                    bytes_to_transfer: 13,
                    bytes_transferred: 0,
                },
                halted: true,
                in_flight: false,
                ..EpState::default()
            },
        );

        // 1. no_clear_feature=true is rejected without clearing halt or sending control URBs.
        assert_eq!(
            apply_qubes_ep_reset(&endpoints, &mut eps, 3, true, |_| {
                unreachable!("no_clear_feature=true must fail before CLEAR_FEATURE")
            }),
            Err(Error::new(EINVAL))
        );
        assert!(eps[&3].halted);

        // 2. Failed CLEAR_FEATURE(ENDPOINT_HALT) preserves halted=true and propagates EPIPE/EIO.
        for (urb_status, expected_err) in [(EPIPE, syscall::EPIPE), (-5, EIO)] {
            let mut seen_addr = None;
            let res = apply_qubes_ep_reset(&endpoints, &mut eps, 3, false, |addr| {
                seen_addr = Some(addr);
                Ok(urb_status)
            });
            assert_eq!(seen_addr, Some(0x83));
            assert_eq!(res, Err(Error::new(expected_err)));
            assert!(eps[&3].halted);
            assert_eq!(eps[&3].if_state, EpIfState::Init);
        }

        // 3. Subsequent successful CLEAR_FEATURE clears halted state.
        assert_eq!(
            apply_qubes_ep_reset(&endpoints, &mut eps, 3, false, |addr| {
                assert_eq!(addr, 0x83);
                Ok(0)
            }),
            Ok(())
        );
        assert!(!eps[&3].halted);

        // 4. Unknown endpoint number fails ENOENT.
        assert_eq!(
            apply_qubes_ep_reset(&endpoints, &mut eps, 1, false, |_| Ok(0)),
            Err(Error::new(ENOENT))
        );

        // 5. Raw control requests matching native xhcid restrictions are rejected.
        let blocked = [
            PortReq {
                direction: PortReqDirection::HostToDevice,
                req_type: PortReqTy::Standard,
                req_recipient: PortReqRecipient::Endpoint,
                request: 1, // CLEAR_FEATURE(ENDPOINT_HALT)
                value: 0,
                index: 3,
                length: 0,
                transfers_data: false,
            },
            PortReq {
                direction: PortReqDirection::HostToDevice,
                req_type: PortReqTy::Standard,
                req_recipient: PortReqRecipient::Endpoint,
                request: 3, // SET_FEATURE(ENDPOINT_HALT)
                value: 0,
                index: 3,
                length: 0,
                transfers_data: false,
            },
            PortReq {
                direction: PortReqDirection::HostToDevice,
                req_type: PortReqTy::Standard,
                req_recipient: PortReqRecipient::Device,
                request: 9, // SET_CONFIGURATION
                value: 0,
                index: 0,
                length: 0,
                transfers_data: false,
            },
            PortReq {
                direction: PortReqDirection::HostToDevice,
                req_type: PortReqTy::Standard,
                req_recipient: PortReqRecipient::Interface,
                request: 11, // SET_INTERFACE
                value: 1,
                index: 0,
                length: 0,
                transfers_data: false,
            },
            PortReq {
                direction: PortReqDirection::HostToDevice,
                req_type: PortReqTy::Standard,
                req_recipient: PortReqRecipient::Device,
                request: 5, // SET_ADDRESS
                value: 4,
                index: 0,
                length: 0,
                transfers_data: false,
            },
            PortReq {
                direction: PortReqDirection::HostToDevice,
                req_type: PortReqTy::Class,
                req_recipient: PortReqRecipient::Interface,
                request: 9,
                value: 0x0200,
                index: 0,
                length: 8,
                transfers_data: false,
            },
        ];
        for req in blocked {
            assert_eq!(validate_raw_port_req(&req), Err(Error::new(EINVAL)));
        }
    }

    #[test]
    fn qubes_configure_rejects_flat_endpoint_overflow_beyond_255() {
        let mk_ep = |address: u8| EndpDesc {
            kind: 5,
            address,
            attributes: 2,
            max_packet_size: 512,
            interval: 0,
            ssc: None,
            sspc: None,
        };
        let mk_iface = |num: u8, alt: u8, count: usize| IfDesc {
            kind: 4,
            number: num,
            alternate_setting: alt,
            class: 0xFF,
            sub_class: 0,
            protocol: 0,
            interface_str: None,
            endpoints: (0..count)
                .map(|i| mk_ep(0x81 + (i % 15) as u8))
                .collect(),
            unknown_descs: SmallVec::new(),
        };
        let mk_dev = |ifaces: Vec<IfDesc>| DevDesc {
            kind: 1,
            usb: 0x0200,
            class: 0,
            sub_class: 0,
            protocol: 0,
            packet_size: 64,
            vendor: 0x1234,
            product: 0x5678,
            release: 0x0100,
            manufacturer_str: None,
            product_str: None,
            serial_str: None,
            config_descs: smallvec::smallvec![ConfDesc {
                kind: 2,
                configuration_value: 1,
                configuration: None,
                attributes: 0x80,
                max_power: 50,
                interface_descs: SmallVec::from_vec(ifaces),
                unknown_descs: SmallVec::new(),
            }],
        };

        let req_alt0 = ConfigureEndpointsReq {
            config_desc: 1,
            interface_desc: Some(0),
            alternate_setting: Some(0),
            hub_ports: None,
        };

        // 255 flat endpoints (254 inactive + 1 active) succeeds and exposes #255.
        let dev_255 = mk_dev(vec![mk_iface(0, 1, 254), mk_iface(0, 0, 1)]);
        let mut cfg = None;
        let mut alts = Vec::new();
        let mut endpoints = BTreeMap::new();
        let mut eps = BTreeMap::new();
        apply_qubes_configure(
            &dev_255,
            &mut cfg,
            &mut alts,
            &mut endpoints,
            &mut eps,
            &req_alt0,
            |_, _, _, _| Ok(0),
        )
        .unwrap();
        assert_eq!(endpoints.len(), 1);
        assert!(endpoints.contains_key(&255));

        // 256 flat endpoints: both (255 inactive + 1 active) and (1 active + 255 inactive)
        // fail EIO before issuing any control URBs.
        for ifaces in [
            vec![mk_iface(0, 1, 255), mk_iface(0, 0, 1)],
            vec![mk_iface(0, 0, 1), mk_iface(0, 1, 255)],
        ] {
            let dev_256 = mk_dev(ifaces);
            let mut f_cfg = None;
            let mut f_alts = Vec::new();
            let mut f_endpoints = BTreeMap::new();
            let mut f_eps = BTreeMap::new();
            let res = apply_qubes_configure(
                &dev_256,
                &mut f_cfg,
                &mut f_alts,
                &mut f_endpoints,
                &mut f_eps,
                &req_alt0,
                |_, _, _, _| unreachable!("overflow configuration must fail before USB transfers"),
            );
            assert_eq!(res, Err(Error::new(EIO)));
            assert_eq!(f_cfg, None);
            assert!(f_endpoints.is_empty());
        }
    }

    #[test]
    fn qubes_ep_transaction_isolation_preserves_outstanding_state_and_stalls() {
        let ep1 = EndpDesc {
            kind: 5,
            address: 0x81,
            attributes: 2,
            max_packet_size: 512,
            interval: 0,
            ssc: None,
            sspc: None,
        };
        let endpoints: BTreeMap<u8, EndpDesc> = std::iter::once((1u8, ep1)).collect();
        let mut eps = BTreeMap::new();
        let mut ctl_buf = [0u8; 256];
        let mut data_buf = [0u8; 64];

        // 1. Start IN transfer -> WaitingForDataPipe.
        let mut no_ctx = ();
        apply_qubes_ep_ctl_write(
            &endpoints,
            &mut eps,
            1,
            XhciEndpCtlReq::Transfer {
                direction: XhciEndpCtlDirection::In,
                count: 64,
            },
            &mut no_ctx,
            |_, _| unreachable!(),
            |_| unreachable!(),
        )
        .unwrap();

        // Competing Transfer and Status writes fail EBADF without altering WaitingForDataPipe.
        assert_eq!(
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                1,
                XhciEndpCtlReq::Transfer {
                    direction: XhciEndpCtlDirection::In,
                    count: 16,
                },
                &mut no_ctx,
                |_, _| unreachable!(),
                |_| unreachable!(),
            ),
            Err(Error::new(EBADF))
        );
        assert_eq!(
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                1,
                XhciEndpCtlReq::Status,
                &mut no_ctx,
                |_, _| unreachable!(),
                |_| unreachable!(),
            ),
            Err(Error::new(EBADF))
        );
        let k = apply_qubes_ep_ctl_read(&endpoints, &mut eps, 1, &mut ctl_buf).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_buf[..k]).unwrap(),
            XhciEndpCtlRes::Pending
        ));
        assert_eq!(
            eps[&1].if_state,
            EpIfState::WaitingForDataPipe {
                direction: XhciEndpCtlDirection::In,
                bytes_to_transfer: 64,
                bytes_transferred: 0,
            }
        );

        // 2. Data IN completes with Stall -> WaitingForTransferResult(Stalled) + halted=true.
        assert_eq!(
            apply_qubes_ep_data_read(&endpoints, &mut eps, 1, &mut data_buf, |_| Ok((
                PortTransferStatus {
                    kind: PortTransferStatusKind::Stalled,
                    bytes_transferred: 0,
                },
                Vec::new(),
            ))),
            Ok(0)
        );
        assert!(eps[&1].halted);

        // Competing Status or Transfer cannot overwrite unread TransferResult(Stalled).
        assert_eq!(
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                1,
                XhciEndpCtlReq::Status,
                &mut no_ctx,
                |_, _| unreachable!(),
                |_| unreachable!(),
            ),
            Err(Error::new(EBADF))
        );
        assert_eq!(
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                1,
                XhciEndpCtlReq::Transfer {
                    direction: XhciEndpCtlDirection::In,
                    count: 8,
                },
                &mut no_ctx,
                |_, _| unreachable!(),
                |_| unreachable!(),
            ),
            Err(Error::new(EBADF))
        );

        // Short ctl buffer fails EIO without losing unread TransferResult(Stalled).
        let mut tiny_buf = [0u8; 4];
        assert_eq!(
            apply_qubes_ep_ctl_read(&endpoints, &mut eps, 1, &mut tiny_buf),
            Err(Error::new(EIO))
        );

        // Full ctl read consumes TransferResult(Stalled) and returns to Init.
        let k = apply_qubes_ep_ctl_read(&endpoints, &mut eps, 1, &mut ctl_buf).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_buf[..k]).unwrap(),
            XhciEndpCtlRes::TransferResult(PortTransferStatus {
                kind: PortTransferStatusKind::Stalled,
                bytes_transferred: 0,
            })
        ));
        assert_eq!(eps[&1].if_state, EpIfState::Init);

        // Subsequent Status reports Halted; Transfer is rejected EPIPE until Reset.
        apply_qubes_ep_ctl_write(
            &endpoints,
            &mut eps,
            1,
            XhciEndpCtlReq::Status,
            &mut no_ctx,
            |_, _| unreachable!(),
            |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                1,
                XhciEndpCtlReq::Status,
                &mut no_ctx,
                |_, _| unreachable!(),
                |_| unreachable!(),
            ),
            Err(Error::new(EBADF))
        );
        assert_eq!(
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                1,
                XhciEndpCtlReq::Transfer {
                    direction: XhciEndpCtlDirection::In,
                    count: 8,
                },
                &mut no_ctx,
                |_, _| unreachable!(),
                |_| unreachable!(),
            ),
            Err(Error::new(EBADF))
        );
        let k = apply_qubes_ep_ctl_read(&endpoints, &mut eps, 1, &mut ctl_buf).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_buf[..k]).unwrap(),
            XhciEndpCtlRes::Status(EndpointStatus::Halted)
        ));
        assert_eq!(
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                1,
                XhciEndpCtlReq::Transfer {
                    direction: XhciEndpCtlDirection::In,
                    count: 8,
                },
                &mut no_ctx,
                |_, _| unreachable!(),
                |_| unreachable!(),
            ),
            Err(Error::new(syscall::EPIPE))
        );

        // Reset clears halted=false and recovers from abandoned states.
        apply_qubes_ep_ctl_write(
            &endpoints,
            &mut eps,
            1,
            XhciEndpCtlReq::Reset {
                no_clear_feature: false,
            },
            &mut no_ctx,
            |_, _| Ok(0),
            |_| unreachable!(),
        )
        .unwrap();
        assert!(!eps[&1].halted);

        for abandon_req in [
            XhciEndpCtlReq::Transfer {
                direction: XhciEndpCtlDirection::In,
                count: 16,
            },
            XhciEndpCtlReq::Transfer {
                direction: XhciEndpCtlDirection::NoData,
                count: 0,
            },
            XhciEndpCtlReq::Status,
        ] {
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                1,
                abandon_req,
                &mut no_ctx,
                |_, _| unreachable!(),
                |_| Ok(PortTransferStatus::default()),
            )
            .unwrap();
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                1,
                XhciEndpCtlReq::Reset {
                    no_clear_feature: false,
                },
                &mut no_ctx,
                |_, _| Ok(0),
                |_| unreachable!(),
            )
            .unwrap();
            assert_eq!(eps[&1].if_state, EpIfState::Init);
        }

        // Partial OUT transfer stays WaitingForDataPipe across chunks and blocks competing ctl.
        let ep2 = EndpDesc {
            kind: 5,
            address: 0x02,
            attributes: 2,
            max_packet_size: 512,
            interval: 0,
            ssc: None,
            sspc: None,
        };
        let endpoints2: BTreeMap<u8, EndpDesc> = std::iter::once((2u8, ep2)).collect();
        apply_qubes_ep_ctl_write(
            &endpoints2,
            &mut eps,
            2,
            XhciEndpCtlReq::Transfer {
                direction: XhciEndpCtlDirection::Out,
                count: 10,
            },
            &mut no_ctx,
            |_, _| unreachable!(),
            |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            apply_qubes_ep_data_write(&endpoints2, &mut eps, 2, &[1, 2, 3, 4], |_| Ok(
                PortTransferStatus {
                    kind: PortTransferStatusKind::Success,
                    bytes_transferred: 4,
                }
            )),
            Ok(4)
        );
        assert_eq!(
            eps[&2].if_state,
            EpIfState::WaitingForDataPipe {
                direction: XhciEndpCtlDirection::Out,
                bytes_to_transfer: 10,
                bytes_transferred: 4,
            }
        );
        assert_eq!(
            apply_qubes_ep_ctl_write(
                &endpoints2,
                &mut eps,
                2,
                XhciEndpCtlReq::Status,
                &mut no_ctx,
                |_, _| unreachable!(),
                |_| unreachable!(),
            ),
            Err(Error::new(EBADF))
        );
        // Oversized OUT chunk exceeding remaining 6 bytes fails EINVAL and clears state.
        assert_eq!(
            apply_qubes_ep_data_write(&endpoints2, &mut eps, 2, &[0u8; 7], |_| unreachable!()),
            Err(Error::new(EINVAL))
        );
        assert_eq!(eps[&2].if_state, EpIfState::Init);
    }

    #[test]
    fn usbip_reader_rejects_reply_overruns_and_stops_misframed_link() {
        let mk_ret_hdr = |cmd: u32, seq: u32, status: i32, actual: u32, packets: u32| {
            let mut hdr = Vec::with_capacity(48);
            for w in [cmd, seq, 0, 0, 0, status as u32, actual, 0, packets, 0, 0, 0] {
                hdr.extend_from_slice(&w.to_be_bytes());
            }
            hdr
        };

        // 1. Valid short IN reply (8 bytes for 64-byte request) followed by valid OUT reply (4 bytes).
        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        let (tx1, rx1) = channel();
        in_flight.lock().unwrap().pending.insert(
            1,
            PendingUrb {
                submit_id: 1,
                dir_in: true,
                req_len: 64,
                late_stall: None,
                tx: tx1,
            },
        );
        let mut wire = mk_ret_hdr(RET_SUBMIT, 1, 0, 8, 0);
        wire.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let mut cursor = std::io::Cursor::new(wire);
        let ReadReplyOutcome::Submit(r1, reply_tx1) = read_usbip_reply(&mut cursor, &in_flight).unwrap()
        else {
            panic!("expected RET_SUBMIT for seq 1");
        };
        reply_tx1.send(Ok(PendingReply::Submit(r1))).unwrap();
        let PendingReply::Submit(r1) = rx1.recv().unwrap().unwrap() else {
            panic!("expected Submit reply for seq 1");
        };
        assert_eq!(r1.seq, 1);
        assert_eq!(r1.status, 0);
        assert_eq!(r1.actual, 8);
        assert_eq!(r1.data, vec![1, 2, 3, 4, 5, 6, 7, 8]);

        let (tx2, rx2) = channel();
        in_flight.lock().unwrap().pending.insert(
            2,
            PendingUrb {
                submit_id: 2,
                dir_in: false,
                req_len: 4,
                late_stall: None,
                tx: tx2,
            },
        );
        let wire_out = mk_ret_hdr(RET_SUBMIT, 2, 0, 4, u32::MAX);
        let mut cursor_out = std::io::Cursor::new(wire_out);
        let ReadReplyOutcome::Submit(r2, reply_tx2) =
            read_usbip_reply(&mut cursor_out, &in_flight).unwrap()
        else {
            panic!("expected RET_SUBMIT for seq 2");
        };
        reply_tx2.send(Ok(PendingReply::Submit(r2))).unwrap();
        let PendingReply::Submit(r2) = rx2.recv().unwrap().unwrap() else {
            panic!("expected Submit reply for seq 2");
        };
        assert_eq!(r2.seq, 2);
        assert_eq!(r2.status, 0);
        assert_eq!(r2.actual, 4);
        assert!(r2.data.is_empty());

        // 2. 65-byte IN overrun reply fails at header boundary (cursor.position() == 48), fails
        //    all pending waiters, and prevents later misframed frames from being consumed.
        let inf_over = Arc::new(Mutex::new(InFlightUrbs::default()));
        let (tx3, rx3) = channel();
        let (tx4, rx4) = channel();
        inf_over.lock().unwrap().pending.insert(
            3,
            PendingUrb {
                submit_id: 3,
                dir_in: true,
                req_len: 64,
                late_stall: None,
                tx: tx3,
            },
        );
        inf_over.lock().unwrap().pending.insert(
            4,
            PendingUrb {
                submit_id: 4,
                dir_in: false,
                req_len: 4,
                late_stall: None,
                tx: tx4,
            },
        );
        let mut bad_stream = mk_ret_hdr(RET_SUBMIT, 3, 0, 65, 0);
        bad_stream.extend_from_slice(&vec![0xAAu8; 65]);
        bad_stream.extend_from_slice(&mk_ret_hdr(RET_SUBMIT, 4, 0, 4, 0));
        let mut cur_over = std::io::Cursor::new(bad_stream);
        let err = reader_loop(&mut cur_over, Arc::clone(&inf_over)).unwrap_err();
        assert!(err.contains("overrun"), "unexpected error: {err}");
        assert_eq!(cur_over.position(), 48);
        assert!(rx3.recv().unwrap().is_err());
        assert!(rx4.recv().unwrap().is_err());

        // 3. OUT overrun reply stops at header boundary (position 48) and fails pending waiters.
        let inf_out_over = Arc::new(Mutex::new(InFlightUrbs::default()));
        let (tx5, rx5) = channel();
        inf_out_over.lock().unwrap().pending.insert(
            5,
            PendingUrb {
                submit_id: 5,
                dir_in: false,
                req_len: 4,
                late_stall: None,
                tx: tx5,
            },
        );
        let mut cur_out_over = std::io::Cursor::new({
            let mut v = mk_ret_hdr(RET_SUBMIT, 5, 0, 5, 0);
            v.extend_from_slice(&[0xBBu8; 16]);
            v
        });
        let err_out = reader_loop(&mut cur_out_over, Arc::clone(&inf_out_over)).unwrap_err();
        assert!(err_out.contains("overrun"), "unexpected error: {err_out}");
        assert_eq!(cur_out_over.position(), 48);
        assert!(rx5.recv().unwrap().is_err());

        // 4. Unexpected nonzero isochronous descriptor count stops at header boundary (position 48).
        let inf_iso = Arc::new(Mutex::new(InFlightUrbs::default()));
        let (tx6, rx6) = channel();
        inf_iso.lock().unwrap().pending.insert(
            6,
            PendingUrb {
                submit_id: 6,
                dir_in: true,
                req_len: 64,
                late_stall: None,
                tx: tx6,
            },
        );
        let mut cur_iso = std::io::Cursor::new({
            let mut v = mk_ret_hdr(RET_SUBMIT, 6, 0, 8, 1);
            v.extend_from_slice(&[0xCCu8; 32]);
            v
        });
        let err_iso = reader_loop(&mut cur_iso, Arc::clone(&inf_iso)).unwrap_err();
        assert!(err_iso.contains("isochronous"), "unexpected error: {err_iso}");
        assert_eq!(cur_iso.position(), 48);
        assert!(rx6.recv().unwrap().is_err());

        // 5. Wrong command (CMD_SUBMIT instead of RET_SUBMIT) fails at header boundary (position 48)
        //    and leaves the legitimate pending request unconsumed until reader fails the link.
        let inf_cmd = Arc::new(Mutex::new(InFlightUrbs::default()));
        let (tx7, rx7) = channel();
        inf_cmd.lock().unwrap().pending.insert(
            7,
            PendingUrb {
                submit_id: 7,
                dir_in: true,
                req_len: 8,
                late_stall: None,
                tx: tx7,
            },
        );
        let mut cur_cmd = std::io::Cursor::new({
            let mut v = mk_ret_hdr(CMD_SUBMIT, 7, 0, 8, 0);
            v.extend_from_slice(&[0xDDu8; 8]);
            v
        });
        let err_cmd = reader_loop(&mut cur_cmd, Arc::clone(&inf_cmd)).unwrap_err();
        assert!(err_cmd.contains("unexpected reply command"), "unexpected error: {err_cmd}");
        assert_eq!(cur_cmd.position(), 48);
        assert!(rx7.recv().unwrap().is_err());

        // 6. Wrong/unrequested sequence fails at header boundary (position 48) and aborts pending waiters.
        let inf_seq = Arc::new(Mutex::new(InFlightUrbs::default()));
        let (tx8, rx8) = channel();
        inf_seq.lock().unwrap().pending.insert(
            8,
            PendingUrb {
                submit_id: 8,
                dir_in: true,
                req_len: 8,
                late_stall: None,
                tx: tx8,
            },
        );
        let mut cur_seq = std::io::Cursor::new({
            let mut v = mk_ret_hdr(RET_SUBMIT, 99, 0, 8, 0);
            v.extend_from_slice(&[0xEEu8; 8]);
            v
        });
        let err_seq = reader_loop(&mut cur_seq, Arc::clone(&inf_seq)).unwrap_err();
        assert!(err_seq.contains("unrequested reply"), "unexpected error: {err_seq}");
        assert_eq!(cur_seq.position(), 48);
        assert!(rx8.recv().unwrap().is_err());
    }

    #[test]
    fn qubes_ep_rejects_direction_mismatch_and_submits_real_nodata_zlp() {
        let ep_in = EndpDesc {
            kind: 5,
            address: 0x81,
            attributes: 2,
            max_packet_size: 512,
            interval: 0,
            ssc: None,
            sspc: None,
        };
        let ep_out = EndpDesc {
            kind: 5,
            address: 0x02,
            attributes: 2,
            max_packet_size: 512,
            interval: 0,
            ssc: None,
            sspc: None,
        };
        let endpoints: BTreeMap<u8, EndpDesc> = [(1u8, ep_in), (2u8, ep_out)].into_iter().collect();
        let mut eps = BTreeMap::new();
        let mut no_ctx = ();

        // 1. Transfer(In, 64) on OUT ep 2 fails EBADF, leaves Init intact, and allows Status + Out.
        assert_eq!(
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                2,
                XhciEndpCtlReq::Transfer {
                    direction: XhciEndpCtlDirection::In,
                    count: 64,
                },
                &mut no_ctx,
                |_, _| unreachable!(),
                |_| unreachable!(),
            ),
            Err(Error::new(EBADF))
        );
        assert_eq!(eps[&2].if_state, EpIfState::Init);
        let mut dummy_in = [0u8; 8];
        assert_eq!(
            apply_qubes_ep_data_read(&endpoints, &mut eps, 2, &mut dummy_in, |_| unreachable!()),
            Err(Error::new(EBADF))
        );

        // 2. Transfer(Out, 64) on IN ep 1 fails EBADF, leaves Init intact, and allows Status + In.
        assert_eq!(
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                1,
                XhciEndpCtlReq::Transfer {
                    direction: XhciEndpCtlDirection::Out,
                    count: 64,
                },
                &mut no_ctx,
                |_, _| unreachable!(),
                |_| unreachable!(),
            ),
            Err(Error::new(EBADF))
        );
        assert_eq!(eps[&1].if_state, EpIfState::Init);
        assert_eq!(
            apply_qubes_ep_data_write(&endpoints, &mut eps, 1, &[1, 2], |_| unreachable!()),
            Err(Error::new(EBADF))
        );

        // Subsequent Status and valid-direction Transfer succeed cleanly on both endpoints.
        for (n, dir) in [
            (1u8, XhciEndpCtlDirection::In),
            (2u8, XhciEndpCtlDirection::Out),
        ] {
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                n,
                XhciEndpCtlReq::Status,
                &mut no_ctx,
                |_, _| unreachable!(),
                |_| unreachable!(),
            )
            .unwrap();
            let mut ctl_buf = [0u8; 256];
            let k = apply_qubes_ep_ctl_read(&endpoints, &mut eps, n, &mut ctl_buf).unwrap();
            assert!(matches!(
                serde_json::from_slice::<XhciEndpCtlRes>(&ctl_buf[..k]).unwrap(),
                XhciEndpCtlRes::Status(EndpointStatus::Enabled)
            ));
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                n,
                XhciEndpCtlReq::Transfer {
                    direction: dir,
                    count: 8,
                },
                &mut no_ctx,
                |_, _| unreachable!(),
                |_| unreachable!(),
            )
            .unwrap();
            assert_eq!(
                eps[&n].if_state,
                EpIfState::WaitingForDataPipe {
                    direction: dir,
                    bytes_to_transfer: 8,
                    bytes_transferred: 0,
                }
            );
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                n,
                XhciEndpCtlReq::Reset {
                    no_clear_feature: false,
                },
                &mut no_ctx,
                |_, _| Ok(0),
                |_| unreachable!(),
            )
            .unwrap();
        }

        // 3. Transfer(NoData) submits a real ZLP rather than synthesizing completion:
        //    transport error keeps Init; nonzero actual fails EIO; Success -> WaitingForTransferResult;
        //    Stall sets halted and WaitingForTransferResult(Stalled).
        let mut nodata_calls = 0usize;
        assert_eq!(
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                2,
                XhciEndpCtlReq::Transfer {
                    direction: XhciEndpCtlDirection::NoData,
                    count: 0,
                },
                &mut nodata_calls,
                |_, _| unreachable!(),
                |calls| {
                    *calls += 1;
                    Err(Error::new(EIO))
                },
            ),
            Err(Error::new(EIO))
        );
        assert_eq!(nodata_calls, 1);
        assert_eq!(eps[&2].if_state, EpIfState::Init);

        assert_eq!(
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                2,
                XhciEndpCtlReq::Transfer {
                    direction: XhciEndpCtlDirection::NoData,
                    count: 0,
                },
                &mut nodata_calls,
                |_, _| unreachable!(),
                |calls| {
                    *calls += 1;
                    Ok(PortTransferStatus {
                        kind: PortTransferStatusKind::Success,
                        bytes_transferred: 1,
                    })
                },
            ),
            Err(Error::new(EIO))
        );
        assert_eq!(nodata_calls, 2);
        assert_eq!(eps[&2].if_state, EpIfState::Init);

        apply_qubes_ep_ctl_write(
            &endpoints,
            &mut eps,
            2,
            XhciEndpCtlReq::Transfer {
                direction: XhciEndpCtlDirection::NoData,
                count: 0,
            },
            &mut nodata_calls,
            |_, _| unreachable!(),
            |calls| {
                *calls += 1;
                Ok(PortTransferStatus {
                    kind: PortTransferStatusKind::Stalled,
                    bytes_transferred: 0,
                })
            },
        )
        .unwrap();
        assert_eq!(nodata_calls, 3);
        assert!(eps[&2].halted);
        assert!(matches!(
            eps[&2].if_state,
            EpIfState::WaitingForTransferResult(PortTransferStatus {
                kind: PortTransferStatusKind::Stalled,
                bytes_transferred: 0,
            })
        ));
    }

    #[test]
    fn qubes_raw_req_enforces_exact_buffer_length_and_preserves_short_in_reads() {
        // 1. IN request with length=64 preserves state on mismatched read buffer lengths.
        let req_in = PortReq {
            direction: PortReqDirection::DeviceToHost,
            req_type: PortReqTy::Class,
            req_recipient: PortReqRecipient::Interface,
            request: 0x01,
            value: 0x0100,
            index: 0,
            length: 64,
            transfers_data: true,
        };
        let mut slot = None;
        let json_in = serde_json::to_vec(&req_in).unwrap();
        assert_eq!(
            apply_qubes_raw_req_write(&mut slot, &json_in, |_, _, _, _, _, _| unreachable!()),
            Ok(json_in.len())
        );
        assert!(matches!(
            slot,
            Some(r)
                if r.direction == PortReqDirection::DeviceToHost
                    && r.request == 0x01
                    && r.value == 0x0100
                    && r.length == 64
        ));

        let mut short_caller = [0u8; 8];
        assert_eq!(
            apply_qubes_raw_req_read(&mut slot, &mut short_caller, |_, _, _, _, _, _| {
                unreachable!("short read buffer must fail EINVAL before submitting URB")
            }),
            Err(Error::new(EINVAL))
        );
        assert!(matches!(
            slot,
            Some(r)
                if r.direction == PortReqDirection::DeviceToHost
                    && r.request == 0x01
                    && r.value == 0x0100
                    && r.length == 64
        ));

        let mut long_caller = [0u8; 128];
        assert_eq!(
            apply_qubes_raw_req_read(&mut slot, &mut long_caller, |_, _, _, _, _, _| {
                unreachable!("oversized read buffer must fail EINVAL before submitting URB")
            }),
            Err(Error::new(EINVAL))
        );
        assert!(matches!(
            slot,
            Some(r)
                if r.direction == PortReqDirection::DeviceToHost
                    && r.request == 0x01
                    && r.value == 0x0100
                    && r.length == 64
        ));

        // Exact 64-byte read buffer accepts valid 8-byte short response and clears slot.
        let mut exact_buf = [0u8; 64];
        let payload = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        let n = apply_qubes_raw_req_read(&mut slot, &mut exact_buf, |_, _, _, _, _, len| {
            assert_eq!(len, 64);
            Ok(Urb {
                status: 0,
                data: payload.to_vec(),
                actual: payload.len(),
            })
        })
        .unwrap();
        assert_eq!(n, 8);
        assert_eq!(&exact_buf[..8], &payload);
        assert!(slot.is_none());

        // Overrun response > buf.len() returns EIO and consumes slot.
        let mut slot_over = Some(req_in);
        assert_eq!(
            apply_qubes_raw_req_read(&mut slot_over, &mut exact_buf, |_, _, _, _, _, _| Ok(Urb {
                status: 0,
                data: vec![0xAA; 65],
                actual: 65,
            })),
            Err(Error::new(EIO))
        );
        assert!(slot_over.is_none());

        // 2. OUT request preserves slot on mismatched buffer length and succeeds on exact match.
        let req_out = PortReq {
            direction: PortReqDirection::HostToDevice,
            req_type: PortReqTy::Class,
            req_recipient: PortReqRecipient::Interface,
            request: 0x09,
            value: 0x0200,
            index: 0,
            length: 4,
            transfers_data: true,
        };
        let mut slot_out = Some(req_out);
        assert_eq!(
            apply_qubes_raw_req_write(&mut slot_out, &[1, 2], |_, _, _, _, _, _| {
                unreachable!("mismatched OUT length must fail before submitting URB")
            }),
            Err(Error::new(EINVAL))
        );
        assert!(matches!(
            slot_out,
            Some(r)
                if r.direction == PortReqDirection::HostToDevice
                    && r.request == 0x09
                    && r.value == 0x0200
                    && r.length == 4
        ));

        assert_eq!(
            apply_qubes_raw_req_write(&mut slot_out, &[1, 2, 3, 4], |_, _, _, _, out, len| {
                assert_eq!(out, &[1, 2, 3, 4]);
                assert_eq!(len, 0);
                Ok(Urb {
                    status: 0,
                    data: Vec::new(),
                    actual: 4,
                })
            }),
            Ok(4)
        );
        assert!(slot_out.is_none());

        // Control OUT and NoData reject mismatched completion lengths (actual != expected).
        let mut slot_out_short = Some(req_out);
        assert_eq!(
            apply_qubes_raw_req_write(&mut slot_out_short, &[1, 2, 3, 4], |_, _, _, _, _, _| {
                Ok(Urb {
                    status: 0,
                    data: Vec::new(),
                    actual: 2,
                })
            }),
            Err(Error::new(EIO))
        );
        assert!(slot_out_short.is_none());

        let mut slot_out_over = Some(req_out);
        assert_eq!(
            apply_qubes_raw_req_write(&mut slot_out_over, &[1, 2, 3, 4], |_, _, _, _, _, _| {
                Ok(Urb {
                    status: 0,
                    data: Vec::new(),
                    actual: 5,
                })
            }),
            Err(Error::new(EIO))
        );
        assert!(slot_out_over.is_none());

        let req_nodata = PortReq {
            direction: PortReqDirection::HostToDevice,
            req_type: PortReqTy::Class,
            req_recipient: PortReqRecipient::Interface,
            request: 0x0A,
            value: 0,
            index: 0,
            length: 0,
            transfers_data: false,
        };
        let json_nodata = serde_json::to_vec(&req_nodata).unwrap();
        let mut slot_nodata = None;
        assert_eq!(
            apply_qubes_raw_req_write(&mut slot_nodata, &json_nodata, |_, _, _, _, _, _| {
                Ok(Urb {
                    status: 0,
                    data: Vec::new(),
                    actual: 1,
                })
            }),
            Err(Error::new(EIO))
        );
        assert!(slot_nodata.is_none());
    }

    struct ChannelReader {
        rx: std::sync::mpsc::Receiver<Vec<u8>>,
        buf: VecDeque<u8>,
    }

    impl Read for ChannelReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            while self.buf.is_empty() {
                let Ok(chunk) = self.rx.recv() else {
                    return Ok(0);
                };
                self.buf.extend(chunk);
            }
            let n = out.len().min(self.buf.len());
            for byte in out.iter_mut().take(n) {
                *byte = self.buf.pop_front().unwrap();
            }
            Ok(n)
        }
    }

    struct ChannelWriter {
        tx: Sender<Vec<u8>>,
    }

    impl Write for ChannelWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.tx
                .send(buf.to_vec())
                .map_err(|_| io::Error::other("channel closed"))?;
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn channel_pair() -> (ChannelWriter, ChannelReader) {
        let (tx, rx) = channel();
        (
            ChannelWriter { tx },
            ChannelReader {
                rx,
                buf: VecDeque::new(),
            },
        )
    }

    #[test]
    fn qubes_preserves_pending_transfers_on_direction_mismatch_and_rejects_nonzero_nodata() {
        let ep_in = EndpDesc {
            kind: 5,
            address: 0x81,
            attributes: 2,
            max_packet_size: 512,
            interval: 0,
            ssc: None,
            sspc: None,
        };
        let ep_out = EndpDesc {
            kind: 5,
            address: 0x02,
            attributes: 2,
            max_packet_size: 512,
            interval: 0,
            ssc: None,
            sspc: None,
        };
        let endpoints: BTreeMap<u8, EndpDesc> = [(1u8, ep_in), (2u8, ep_out)].into_iter().collect();
        let mut eps = BTreeMap::new();
        let mut no_ctx = ();

        // 1. Valid pending OUT transfer (at 0/8 AND 4/8) is preserved across wrong-direction data read.
        apply_qubes_ep_ctl_write(
            &endpoints,
            &mut eps,
            2,
            XhciEndpCtlReq::Transfer {
                direction: XhciEndpCtlDirection::Out,
                count: 8,
            },
            &mut no_ctx,
            |_, _| unreachable!(),
            |_| unreachable!(),
        )
        .unwrap();
        let mut dummy_in = [0u8; 4];
        assert_eq!(
            apply_qubes_ep_data_read(&endpoints, &mut eps, 2, &mut dummy_in, |_| unreachable!()),
            Err(Error::new(EBADF))
        );
        assert_eq!(
            eps[&2].if_state,
            EpIfState::WaitingForDataPipe {
                direction: XhciEndpCtlDirection::Out,
                bytes_to_transfer: 8,
                bytes_transferred: 0,
            }
        );
        assert_eq!(
            apply_qubes_ep_data_write(&endpoints, &mut eps, 2, &[1, 2, 3, 4], |_| Ok(
                PortTransferStatus {
                    kind: PortTransferStatusKind::Success,
                    bytes_transferred: 4,
                }
            )),
            Ok(4)
        );
        // Erroneous read mid-transfer also preserves 4/8 progress.
        assert_eq!(
            apply_qubes_ep_data_read(&endpoints, &mut eps, 2, &mut dummy_in, |_| unreachable!()),
            Err(Error::new(EBADF))
        );
        assert_eq!(
            eps[&2].if_state,
            EpIfState::WaitingForDataPipe {
                direction: XhciEndpCtlDirection::Out,
                bytes_to_transfer: 8,
                bytes_transferred: 4,
            }
        );
        assert_eq!(
            apply_qubes_ep_data_write(&endpoints, &mut eps, 2, &[5, 6, 7, 8], |_| Ok(
                PortTransferStatus {
                    kind: PortTransferStatusKind::Success,
                    bytes_transferred: 4,
                }
            )),
            Ok(4)
        );
        assert_eq!(
            eps[&2].if_state,
            EpIfState::WaitingForTransferResult(PortTransferStatus {
                kind: PortTransferStatusKind::Success,
                bytes_transferred: 8,
            })
        );

        // 2. Mirrored valid pending IN transfer (at 0/8 AND 4/8) is preserved across wrong-direction write.
        apply_qubes_ep_ctl_write(
            &endpoints,
            &mut eps,
            1,
            XhciEndpCtlReq::Transfer {
                direction: XhciEndpCtlDirection::In,
                count: 8,
            },
            &mut no_ctx,
            |_, _| unreachable!(),
            |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            apply_qubes_ep_data_write(&endpoints, &mut eps, 1, &[9, 9], |_| unreachable!()),
            Err(Error::new(EBADF))
        );
        assert_eq!(
            eps[&1].if_state,
            EpIfState::WaitingForDataPipe {
                direction: XhciEndpCtlDirection::In,
                bytes_to_transfer: 8,
                bytes_transferred: 0,
            }
        );
        assert_eq!(
            apply_qubes_ep_data_read(&endpoints, &mut eps, 1, &mut dummy_in, |_| Ok((
                PortTransferStatus {
                    kind: PortTransferStatusKind::Success,
                    bytes_transferred: 4,
                },
                vec![1, 2, 3, 4],
            ))),
            Ok(4)
        );
        assert_eq!(
            apply_qubes_ep_data_write(&endpoints, &mut eps, 1, &[9, 9], |_| unreachable!()),
            Err(Error::new(EBADF))
        );
        assert_eq!(
            eps[&1].if_state,
            EpIfState::WaitingForDataPipe {
                direction: XhciEndpCtlDirection::In,
                bytes_to_transfer: 8,
                bytes_transferred: 4,
            }
        );
        assert_eq!(
            apply_qubes_ep_data_read(&endpoints, &mut eps, 1, &mut dummy_in, |_| Ok((
                PortTransferStatus {
                    kind: PortTransferStatusKind::Success,
                    bytes_transferred: 4,
                },
                vec![5, 6, 7, 8],
            ))),
            Ok(4)
        );
        assert_eq!(
            eps[&1].if_state,
            EpIfState::WaitingForTransferResult(PortTransferStatus {
                kind: PortTransferStatusKind::Success,
                bytes_transferred: 8,
            })
        );

        // 3. NoData with nonzero count fails EINVAL before submission without changing Init.
        eps.clear();
        for bad_count in [1u32, 8, 64] {
            assert_eq!(
                apply_qubes_ep_ctl_write(
                    &endpoints,
                    &mut eps,
                    2,
                    XhciEndpCtlReq::Transfer {
                        direction: XhciEndpCtlDirection::NoData,
                        count: bad_count,
                    },
                    &mut no_ctx,
                    |_, _| unreachable!(),
                    |_| unreachable!(),
                ),
                Err(Error::new(EINVAL))
            );
            assert!(eps.get(&2).is_none());
        }
        assert_eq!(
            apply_qubes_ep_ctl_write(
                &endpoints,
                &mut eps,
                2,
                XhciEndpCtlReq::Transfer {
                    direction: XhciEndpCtlDirection::Out,
                    count: 4,
                },
                &mut no_ctx,
                |_, _| unreachable!(),
                |_| unreachable!(),
            ),
            Ok(())
        );
    }

    #[test]
    fn qubes_rejects_isochronous_endpoints_and_reports_cumulative_multi_op_bytes() {
        let iso_in = EndpDesc {
            kind: 5,
            address: 0x85,
            attributes: 1, // Isoch
            max_packet_size: 1024,
            interval: 1,
            ssc: None,
            sspc: None,
        };
        let iso_out = EndpDesc {
            kind: 5,
            address: 0x06,
            attributes: 1, // Isoch
            max_packet_size: 1024,
            interval: 1,
            ssc: None,
            sspc: None,
        };
        let bulk_in = EndpDesc {
            kind: 5,
            address: 0x81,
            attributes: 2,
            max_packet_size: 512,
            interval: 0,
            ssc: None,
            sspc: None,
        };
        let endpoints: BTreeMap<u8, EndpDesc> =
            [(1u8, bulk_in), (2u8, iso_in), (3u8, iso_out)]
                .into_iter()
                .collect();
        let mut eps = BTreeMap::new();
        let mut no_ctx = ();

        // Isochronous transfers (IN, OUT, and NoData) fail ENOSYS locally without mutating state.
        for (n, dir, cnt) in [
            (2u8, XhciEndpCtlDirection::In, 16u32),
            (2u8, XhciEndpCtlDirection::NoData, 0u32),
            (3u8, XhciEndpCtlDirection::Out, 16u32),
            (3u8, XhciEndpCtlDirection::NoData, 0u32),
        ] {
            assert_eq!(
                apply_qubes_ep_ctl_write(
                    &endpoints,
                    &mut eps,
                    n,
                    XhciEndpCtlReq::Transfer {
                        direction: dir,
                        count: cnt,
                    },
                    &mut no_ctx,
                    |_, _| unreachable!(),
                    |_| unreachable!("isochronous NoData must fail before Link submission"),
                ),
                Err(Error::new(ENOSYS))
            );
        }
        let mut buf4 = [0u8; 4];
        assert_eq!(
            apply_qubes_ep_data_read(&endpoints, &mut eps, 2, &mut buf4, |_| unreachable!()),
            Err(Error::new(ENOSYS))
        );
        assert_eq!(
            apply_qubes_ep_data_write(&endpoints, &mut eps, 3, &buf4, |_| unreachable!()),
            Err(Error::new(ENOSYS))
        );

        let (link_w, _link_r) = channel_pair();
        let link = Link::new(
            link_w,
            1,
            UsbSpeed::High,
            Arc::new(Mutex::new(InFlightUrbs::default())),
        );
        assert_eq!(
            submit_ep_transfer_cancellable(
                "test",
                &link,
                iso_in,
                XhciEndpCtlDirection::In,
                &[],
                8,
                None,
                None,
            )
            .res,
            Err(Error::new(ENOSYS))
        );

        // Multi-op cumulative reporting on short packet (4 + 2 = 6) and stall (4 + 0 = 4).
        apply_qubes_ep_ctl_write(
            &endpoints,
            &mut eps,
            1,
            XhciEndpCtlReq::Transfer {
                direction: XhciEndpCtlDirection::In,
                count: 8,
            },
            &mut no_ctx,
            |_, _| unreachable!(),
            |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            apply_qubes_ep_data_read(&endpoints, &mut eps, 1, &mut buf4, |_| Ok((
                PortTransferStatus {
                    kind: PortTransferStatusKind::Success,
                    bytes_transferred: 4,
                },
                vec![1, 2, 3, 4],
            ))),
            Ok(4)
        );
        assert_eq!(
            apply_qubes_ep_data_read(&endpoints, &mut eps, 1, &mut buf4, |_| Ok((
                PortTransferStatus {
                    kind: PortTransferStatusKind::ShortPacket,
                    bytes_transferred: 2,
                },
                vec![5, 6],
            ))),
            Ok(2)
        );
        assert_eq!(
            eps[&1].if_state,
            EpIfState::WaitingForTransferResult(PortTransferStatus {
                kind: PortTransferStatusKind::ShortPacket,
                bytes_transferred: 6,
            })
        );

        eps.get_mut(&1).unwrap().if_state = EpIfState::Init;
        apply_qubes_ep_ctl_write(
            &endpoints,
            &mut eps,
            1,
            XhciEndpCtlReq::Transfer {
                direction: XhciEndpCtlDirection::In,
                count: 8,
            },
            &mut no_ctx,
            |_, _| unreachable!(),
            |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            apply_qubes_ep_data_read(&endpoints, &mut eps, 1, &mut buf4, |_| Ok((
                PortTransferStatus {
                    kind: PortTransferStatusKind::Success,
                    bytes_transferred: 4,
                },
                vec![1, 2, 3, 4],
            ))),
            Ok(4)
        );
        assert_eq!(
            apply_qubes_ep_data_read(&endpoints, &mut eps, 1, &mut buf4, |_| Ok((
                PortTransferStatus {
                    kind: PortTransferStatusKind::Stalled,
                    bytes_transferred: 0,
                },
                Vec::new(),
            ))),
            Ok(0)
        );
        assert_eq!(
            eps[&1].if_state,
            EpIfState::WaitingForTransferResult(PortTransferStatus {
                kind: PortTransferStatusKind::Stalled,
                bytes_transferred: 4,
            })
        );
    }

    #[test]
    fn usb_speed_and_interrupt_interval_encode_frames_and_microframes() {
        assert_eq!(UsbSpeed::parse("1.5"), Ok(UsbSpeed::Low));
        assert_eq!(UsbSpeed::parse("12"), Ok(UsbSpeed::Full));
        assert_eq!(UsbSpeed::parse("480\n"), Ok(UsbSpeed::High));
        assert_eq!(UsbSpeed::parse("53.3-480"), Ok(UsbSpeed::High));
        assert_eq!(UsbSpeed::parse("5000"), Ok(UsbSpeed::Super));
        assert_eq!(UsbSpeed::parse("10000"), Ok(UsbSpeed::SuperPlus));
        assert_eq!(UsbSpeed::parse("20000"), Ok(UsbSpeed::SuperPlus));
        assert!(UsbSpeed::parse("bogus").is_err());

        for &sp in &[UsbSpeed::Low, UsbSpeed::Full] {
            assert_eq!(usbip_interrupt_interval(sp, 0), 1);
            assert_eq!(usbip_interrupt_interval(sp, 10), 10);
            assert_eq!(usbip_interrupt_interval(sp, 255), 255);
        }
        for &sp in &[UsbSpeed::High, UsbSpeed::Super, UsbSpeed::SuperPlus] {
            assert_eq!(usbip_interrupt_interval(sp, 0), 1);
            assert_eq!(usbip_interrupt_interval(sp, 1), 1);
            assert_eq!(usbip_interrupt_interval(sp, 4), 8);
            assert_eq!(usbip_interrupt_interval(sp, 16), 32768);
            assert_eq!(usbip_interrupt_interval(sp, 255), 32768);
        }
    }

    #[test]
    fn concurrent_usb_wire_framing_supports_ooo_sibling_ops_and_real_zlp() {
        let mk_ep = |address: u8, attributes: u8, mps: u16, interval: u8| EndpDesc {
            kind: 5,
            address,
            attributes,
            max_packet_size: mps,
            interval,
            ssc: None,
            sspc: None,
        };
        let mk_iface = |num: u8, class: u8, sub_class: u8, protocol: u8, eps: &[EndpDesc]| IfDesc {
            kind: 4,
            number: num,
            alternate_setting: 0,
            class,
            sub_class,
            protocol,
            interface_str: None,
            endpoints: SmallVec::from_slice(eps),
            unknown_descs: SmallVec::new(),
        };
        let dev = DevDesc {
            kind: 1,
            usb: 0x0200,
            class: 0,
            sub_class: 0,
            protocol: 0,
            packet_size: 64,
            vendor: 0x1234,
            product: 0x5678,
            release: 0x0100,
            manufacturer_str: None,
            product_str: None,
            serial_str: None,
            config_descs: smallvec::smallvec![ConfDesc {
                kind: 2,
                configuration_value: 1,
                configuration: None,
                attributes: 0x80,
                max_power: 50,
                interface_descs: smallvec::smallvec![
                    mk_iface(0, 3, 1, 1, &[mk_ep(0x81, 3, 8, 4)]),
                    mk_iface(1, 8, 6, 0x50, &[mk_ep(0x02, 2, 512, 0), mk_ep(0x83, 2, 512, 0)]),
                ],
                unknown_descs: SmallVec::new(),
            }],
        };

        let (link_w, mut backend_r) = channel_pair();
        let (mut backend_w, link_r) = channel_pair();
        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        {
            let inf = Arc::clone(&in_flight);
            std::thread::spawn(move || {
                let _ = reader_loop(link_r, inf);
            });
        }
        let link = Arc::new(Link::new(link_w, 0x0002_0001, UsbSpeed::High, in_flight));
        let desc_json = serde_json::to_vec(&dev).unwrap();
        let usb = Arc::new(Usb::new("usb.qubes-test".into(), link, dev, desc_json));

        let read_cmd = |r: &mut ChannelReader| -> ([u32; 12], [u8; 8], Vec<u8>) {
            let mut hdr = [0u8; 48];
            r.read_exact(&mut hdr).unwrap();
            let mut w = [0u32; 12];
            for (i, slot) in w.iter_mut().enumerate() {
                *slot = u32::from_be_bytes(hdr[i * 4..i * 4 + 4].try_into().unwrap());
            }
            let setup: [u8; 8] = hdr[40..48].try_into().unwrap();
            let out_len = if w[3] == 0 { w[6] as usize } else { 0 };
            let mut out = vec![0u8; out_len];
            if out_len > 0 {
                r.read_exact(&mut out).unwrap();
            }
            (w, setup, out)
        };
        let send_ret = |w: &mut ChannelWriter, seq: u32, status: i32, actual: u32, payload: &[u8]| {
            let mut hdr = Vec::with_capacity(48 + payload.len());
            for word in [
                RET_SUBMIT,
                seq,
                0,
                0,
                0,
                status as u32,
                actual,
                0,
                0,
                0,
                0,
                0,
            ] {
                hdr.extend_from_slice(&word.to_be_bytes());
            }
            hdr.extend_from_slice(payload);
            w.write_all(&hdr).unwrap();
            w.flush().unwrap();
        };

        let cfg_req = ConfigureEndpointsReq {
            config_desc: 1,
            interface_desc: Some(0),
            alternate_setting: Some(0),
            hub_ports: None,
        };
        let cfg_req2 = ConfigureEndpointsReq {
            config_desc: 1,
            interface_desc: Some(1),
            alternate_setting: Some(0),
            hub_ports: None,
        };

        // Backend mock handles concurrent requests and explicitly delays HID seq until siblings complete.
        let hid_urb_seen = Arc::new(Mutex::new(None::<(u32, u32)>));
        let hid_urb_seen_b = Arc::clone(&hid_urb_seen);
        let backend = std::thread::spawn(move || {
            // 1. Only ONE SET_CONFIGURATION(1) arrives from two concurrent configure() calls.
            let (w_cfg, setup_cfg, out_cfg) = read_cmd(&mut backend_r);
            assert_eq!(w_cfg[0], CMD_SUBMIT);
            assert_eq!(w_cfg[4], 0);
            assert_eq!(setup_cfg[1], 9);
            assert!(out_cfg.is_empty());
            send_ret(&mut backend_w, w_cfg[1], 0, 0, &[]);

            // 2. Receive HID interrupt-IN (ep 1) and hold its reply while sibling bulk + EP0 + ZLP finish!
            let (w_hid, _, _) = read_cmd(&mut backend_r);
            assert_eq!(w_hid[0], CMD_SUBMIT);
            assert_eq!(w_hid[3], 1); // IN
            assert_eq!(w_hid[4], 1); // ep 0x81 & 0x7f
            assert_eq!(w_hid[6], 8);
            // High-Speed bInterval=4 -> 8 microframes on USB/IP wire.
            assert_eq!(w_hid[9], 8);
            *hid_urb_seen_b.lock().unwrap() = Some((w_hid[1], w_hid[9]));

            // 3. Sibling bulk OUT transfer (ep 2) completes out of order before HID reply.
            let (w_out, _, out_data) = read_cmd(&mut backend_r);
            assert_eq!(w_out[0], CMD_SUBMIT);
            assert_eq!(w_out[3], 0); // OUT
            assert_eq!(w_out[4], 2);
            assert_eq!(out_data, vec![0xAA, 0xBB, 0xCC, 0xDD]);
            send_ret(&mut backend_w, w_out[1], 0, 4, &[]);

            // 4. Sibling raw EP0 control IN request completes out of order before HID reply.
            let (w_ctrl, setup_ctrl, _) = read_cmd(&mut backend_r);
            assert_eq!(w_ctrl[0], CMD_SUBMIT);
            assert_eq!(w_ctrl[3], 1);
            assert_eq!(w_ctrl[4], 0);
            assert_eq!(setup_ctrl[1], 0xFE);
            send_ret(&mut backend_w, w_ctrl[1], 0, 1, &[0x01]);

            // 5. Real zero-length NoData transfer on OUT ep 2 emits exact 48B CMD_SUBMIT with len=0.
            let (w_zlp, _, out_zlp) = read_cmd(&mut backend_r);
            assert_eq!(w_zlp[0], CMD_SUBMIT);
            assert_eq!(w_zlp[3], 0);
            assert_eq!(w_zlp[4], 2);
            assert_eq!(w_zlp[6], 0);
            assert!(out_zlp.is_empty());
            send_ret(&mut backend_w, w_zlp[1], 0, 0, &[]);

            // 6. Now complete the delayed HID interrupt-IN read!
            send_ret(&mut backend_w, w_hid[1], 0, 8, &[1, 2, 3, 4, 5, 6, 7, 8]);
        });

        // Concurrent configure from two threads sends only one SET_CONFIGURATION.
        let usb_c1 = Arc::clone(&usb);
        let usb_c2 = Arc::clone(&usb);
        let c1 = std::thread::spawn(move || usb_c1.configure(&cfg_req));
        let c2 = std::thread::spawn(move || usb_c2.configure(&cfg_req2));
        c1.join().unwrap().unwrap();
        c2.join().unwrap().unwrap();

        let root_fd = usb.scheme_root_handle().unwrap();
        let port_fd = usb.open_handle(root_fd, "port1", 0).unwrap();
        let ep1_ctl = usb.open_handle(port_fd, "endpoints/1/ctl", 0).unwrap();
        let ep1_data = usb.open_handle(port_fd, "endpoints/1/data", 0).unwrap();
        let ep2_ctl = usb.open_handle(port_fd, "endpoints/2/ctl", 0).unwrap();
        let ep2_data = usb.open_handle(port_fd, "endpoints/2/data", 0).unwrap();
        let raw_fd = usb.open_handle(port_fd, "request", 0).unwrap();
        let desc_fd = usb.open_handle(port_fd, "descriptors", 0).unwrap();

        // Start HID interrupt-IN read on Thread 1 and wait until backend observes it in flight.
        let t1_xfer = serde_json::to_vec(&XhciEndpCtlReq::Transfer {
            direction: XhciEndpCtlDirection::In,
            count: 8,
        })
        .unwrap();
        usb.write_handle(ep1_ctl, &t1_xfer).unwrap();
        let usb_t1 = Arc::clone(&usb);
        let hid_handle = std::thread::spawn(move || {
            let mut hid_buf = [0u8; 8];
            let n = usb_t1.read_handle(ep1_data, &mut hid_buf, 0).unwrap();
            (n, hid_buf)
        });
        while hid_urb_seen.lock().unwrap().is_none() {
            std::thread::yield_now();
        }

        // While Thread 1's HID read is STILL blocked, Thread 2 completes descriptors, bulk OUT,
        // EP0 raw control IN, and bulk OUT ZLP NoData transfer.
        let mut desc_buf = [0u8; 64];
        assert_eq!(usb.read_handle(desc_fd, &mut desc_buf, 0).unwrap(), 64);

        let t2_xfer = serde_json::to_vec(&XhciEndpCtlReq::Transfer {
            direction: XhciEndpCtlDirection::Out,
            count: 4,
        })
        .unwrap();
        usb.write_handle(ep2_ctl, &t2_xfer).unwrap();
        assert_eq!(
            usb.write_handle(ep2_data, &[0xAA, 0xBB, 0xCC, 0xDD])
                .unwrap(),
            4
        );
        let mut ctl_res_buf = [0u8; 256];
        let k = usb.read_handle(ep2_ctl, &mut ctl_res_buf, 0).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_res_buf[..k]).unwrap(),
            XhciEndpCtlRes::TransferResult(PortTransferStatus {
                kind: PortTransferStatusKind::Success,
                bytes_transferred: 4,
            })
        ));

        let raw_req = PortReq {
            direction: PortReqDirection::DeviceToHost,
            req_type: PortReqTy::Class,
            req_recipient: PortReqRecipient::Interface,
            request: 0xFE, // GET_MAX_LUN
            value: 0,
            index: 1,
            length: 1,
            transfers_data: true,
        };
        let raw_json = serde_json::to_vec(&raw_req).unwrap();
        usb.write_handle(raw_fd, &raw_json).unwrap();
        let mut lun = [0u8; 1];
        assert_eq!(usb.read_handle(raw_fd, &mut lun, 0).unwrap(), 1);
        assert_eq!(lun, [0x01]);

        let zlp_req = serde_json::to_vec(&XhciEndpCtlReq::Transfer {
            direction: XhciEndpCtlDirection::NoData,
            count: 0,
        })
        .unwrap();
        usb.write_handle(ep2_ctl, &zlp_req).unwrap();
        let kz = usb.read_handle(ep2_ctl, &mut ctl_res_buf, 0).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_res_buf[..kz]).unwrap(),
            XhciEndpCtlRes::TransferResult(PortTransferStatus {
                kind: PortTransferStatusKind::Success,
                bytes_transferred: 0,
            })
        ));

        // HID thread finishes only after backend sends the delayed seq 2 reply.
        let (hid_n, hid_data) = hid_handle.join().unwrap();
        assert_eq!(hid_n, 8);
        assert_eq!(hid_data, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(*hid_urb_seen.lock().unwrap(), Some((2, 8)));

        backend.join().unwrap();
    }

    #[test]
    fn request_pool_runs_concurrent_job_while_another_job_blocks() {
        let pool = RequestPool::new();
        let (started_tx, started_rx) = channel();
        let (unblock_tx, unblock_rx) = channel();
        let (done1_tx, done1_rx) = channel();
        let (done2_tx, done2_rx) = channel();

        pool.try_dispatch((), move |()| {
            started_tx.send(()).unwrap();
            unblock_rx.recv().unwrap();
            done1_tx.send(()).unwrap();
        })
        .unwrap();
        started_rx.recv().unwrap();

        // While job 1 is blocked, job 2 must spawn/run on a second worker and finish immediately.
        pool.try_dispatch((), move |()| {
            done2_tx.send(()).unwrap();
        })
        .unwrap();
        done2_rx.recv().unwrap();
        assert!(done1_rx.try_recv().is_err());

        unblock_tx.send(()).unwrap();
        done1_rx.recv().unwrap();
    }

    #[test]
    fn request_pool_spawns_second_worker_when_two_jobs_race_single_idle_worker() {
        let pool = RequestPool::new();
        let (warm_tx, warm_rx) = channel();
        pool.try_dispatch((), move |()| {
            warm_tx.send(()).unwrap();
        })
        .unwrap();
        warm_rx.recv().unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let st = pool.shared.0.lock().unwrap();
            if st.total_workers == 1 && st.idle_workers == 1 {
                break;
            }
            drop(st);
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for single idle worker"
            );
            std::thread::yield_now();
        }

        let (done2_tx, done2_rx) = channel();
        let (unblock1_tx, unblock1_rx) = channel();
        let (done1_tx, done1_rx) = channel();

        pool.try_dispatch((), move |()| {
            unblock1_rx.recv().unwrap();
            done1_tx.send(()).unwrap();
        })
        .unwrap();
        pool.try_dispatch((), move |()| {
            done2_tx.send(()).unwrap();
        })
        .unwrap();

        done2_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("second job must spawn a second worker when racing a single idle worker");
        unblock1_tx.send(()).unwrap();
        done1_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("first job should finish once unblocked");
    }

    #[test]
    fn request_pool_returns_request_for_error_reply_when_worker_spawn_fails() {
        // Case 1: First worker spawn fails -> request is returned to caller without enqueueing,
        // allowing an immediate explicit EAGAIN error reply instead of silently dropping it.
        let pool_zero = RequestPool::with_spawner(Arc::new(|_| {
            Err(io::Error::new(io::ErrorKind::WouldBlock, "spawn failed"))
        }));
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ran_c = Arc::clone(&ran);
        let returned = pool_zero.try_dispatch(42u32, move |_| {
            ran_c.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        assert_eq!(returned, Err(42u32));
        assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
        {
            let st = pool_zero.shared.0.lock().unwrap();
            assert_eq!(st.total_workers, 0);
            assert!(st.queue.is_empty());
        }

        // Case 2: Worker 1 succeeds and blocks; second worker spawn fails -> request 2 is
        // returned immediately for an error response rather than wedging behind Worker 1.
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts_c = Arc::clone(&attempts);
        let pool_one = RequestPool::with_spawner(Arc::new(move |run| {
            let n = attempts_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                std::thread::Builder::new().spawn(run).map(|_| ())
            } else {
                Err(io::Error::new(io::ErrorKind::WouldBlock, "spawn cap hit"))
            }
        }));
        let (started1_tx, started1_rx) = channel();
        let (unblock1_tx, unblock1_rx) = channel();
        let (done1_tx, done1_rx) = channel();
        pool_one
            .try_dispatch(1u32, move |id| {
                started1_tx.send(id).unwrap();
                unblock1_rx.recv().unwrap();
                done1_tx.send(id).unwrap();
            })
            .unwrap();
        assert_eq!(started1_rx.recv().unwrap(), 1u32);

        let returned2 = pool_one.try_dispatch(99u32, |_| unreachable!());
        assert_eq!(returned2, Err(99u32));
        {
            let st = pool_one.shared.0.lock().unwrap();
            assert_eq!(st.total_workers, 1);
            assert!(st.queue.is_empty());
        }

        unblock1_tx.send(()).unwrap();
        assert_eq!(done1_rx.recv().unwrap(), 1u32);
    }

    #[test]
    fn qubes_state_handle_snapshots_on_open_across_concurrent_configure() {
        let ep_out = EndpDesc {
            kind: 5,
            address: 0x01,
            attributes: 2,
            max_packet_size: 512,
            interval: 0,
            ssc: None,
            sspc: None,
        };
        let dev = DevDesc {
            kind: 1,
            usb: 0x0200,
            class: 0,
            sub_class: 0,
            protocol: 0,
            packet_size: 64,
            vendor: 0x1234,
            product: 0x5678,
            release: 0x0100,
            manufacturer_str: None,
            product_str: None,
            serial_str: None,
            config_descs: smallvec::smallvec![ConfDesc {
                kind: 2,
                configuration_value: 1,
                configuration: None,
                attributes: 0x80,
                max_power: 50,
                interface_descs: smallvec::smallvec![IfDesc {
                    kind: 4,
                    number: 0,
                    alternate_setting: 0,
                    class: 8,
                    sub_class: 6,
                    protocol: 0x50,
                    interface_str: None,
                    endpoints: smallvec::smallvec![ep_out],
                    unknown_descs: SmallVec::new(),
                }],
                unknown_descs: SmallVec::new(),
            }],
        };

        let (link_w, mut backend_r) = channel_pair();
        let (mut backend_w, link_r) = channel_pair();
        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        {
            let inf = Arc::clone(&in_flight);
            std::thread::spawn(move || {
                let _ = reader_loop(link_r, inf);
            });
        }
        let link = Arc::new(Link::new(link_w, 0x0002_0002, UsbSpeed::High, in_flight));
        let desc_json = serde_json::to_vec(&dev).unwrap();
        let usb = Arc::new(Usb::new("usb.qubes-state-test".into(), link, dev, desc_json));

        let backend = std::thread::spawn(move || {
            let mut hdr = [0u8; 48];
            backend_r.read_exact(&mut hdr).unwrap();
            let cmd = u32::from_be_bytes(hdr[0..4].try_into().unwrap());
            let seq = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
            assert_eq!(cmd, CMD_SUBMIT);
            assert_eq!(hdr[41], 9); // SET_CONFIGURATION
            let mut ret = Vec::with_capacity(48);
            for word in [RET_SUBMIT, seq, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0] {
                ret.extend_from_slice(&word.to_be_bytes());
            }
            backend_w.write_all(&ret).unwrap();
            backend_w.flush().unwrap();
        });

        let root_fd = usb.scheme_root_handle().unwrap();
        let port_fd = usb.open_handle(root_fd, "port1", 0).unwrap();
        let state_before_fd = usb.open_handle(port_fd, "state", 0).unwrap();

        let mut stat = Stat::default();
        usb.fstat_handle(state_before_fd, &mut stat).unwrap();
        assert_eq!(stat.st_size, 9);

        let mut addr_bytes = Vec::new();
        let mut chunk = [0u8; 4];
        assert_eq!(usb.read_handle(state_before_fd, &mut chunk, 0).unwrap(), 4);
        addr_bytes.extend_from_slice(&chunk);

        // Configure completes between chunked reads on state_before_fd.
        usb.configure(&ConfigureEndpointsReq {
            config_desc: 1,
            interface_desc: None,
            alternate_setting: None,
            hub_ports: None,
        })
        .unwrap();

        let mut chunk5 = [0u8; 5];
        assert_eq!(usb.read_handle(state_before_fd, &mut chunk5, 4).unwrap(), 5);
        addr_bytes.extend_from_slice(&chunk5);
        // Critical: reading at offset 9 after configuration completes must hit EOF (0),
        // never leaking the extra 'd' of "configured" ("addressedd").
        assert_eq!(usb.read_handle(state_before_fd, &mut chunk, 9).unwrap(), 0);
        usb.fstat_handle(state_before_fd, &mut stat).unwrap();
        assert_eq!(stat.st_size, 9);
        let before_str = std::str::from_utf8(&addr_bytes).unwrap();
        assert_eq!(before_str, "addressed");
        assert_eq!(
            before_str.parse::<xhcid_interface::PortState>().unwrap(),
            xhcid_interface::PortState::Addressed
        );

        // Newly opened state handle snapshots "configured" (len 10) cleanly across chunks.
        let state_after_fd = usb.open_handle(port_fd, "state", 0).unwrap();
        usb.fstat_handle(state_after_fd, &mut stat).unwrap();
        assert_eq!(stat.st_size, 10);
        let mut cfg_bytes = Vec::new();
        let mut off = 0u64;
        loop {
            let n = usb.read_handle(state_after_fd, &mut chunk, off).unwrap();
            if n == 0 {
                break;
            }
            cfg_bytes.extend_from_slice(&chunk[..n]);
            off += n as u64;
        }
        let after_str = std::str::from_utf8(&cfg_bytes).unwrap();
        assert_eq!(after_str, "configured");
        assert_eq!(
            after_str.parse::<xhcid_interface::PortState>().unwrap(),
            xhcid_interface::PortState::Configured
        );

        backend.join().unwrap();
    }

    #[test]
    fn usbip_partial_reply_with_concurrent_writer_failure_wakes_reader_waiter() {
        struct GatedReader {
            inner: ChannelReader,
            reads: usize,
            blocked_in_payload_tx: Option<Sender<()>>,
        }

        impl Read for GatedReader {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                self.reads += 1;
                if self.reads == 3 {
                    if let Some(tx) = self.blocked_in_payload_tx.take() {
                        let _ = tx.send(());
                    }
                }
                self.inner.read(out)
            }
        }

        struct FailOnSecondWriteWriter {
            writes: usize,
            write1_seen_tx: Option<Sender<()>>,
        }

        impl Write for FailOnSecondWriteWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                if self.writes == 1 {
                    if let Some(tx) = self.write1_seen_tx.take() {
                        let _ = tx.send(());
                    }
                    Ok(buf.len())
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "backend write failed",
                    ))
                }
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        // Scenario 1: reader blocks partway through seq=1 payload while seq=2 hits writer failure;
        // seq=1 caller must wake with the writer error even while input stays open without payload.
        let (mut backend_w, link_r) = channel_pair();
        let (blocked_tx, blocked_rx) = channel();
        let (write1_tx, write1_rx) = channel();
        let (urb1_done_tx, urb1_done_rx) = channel();
        let (reader_done_tx, reader_done_rx) = channel();

        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        let gated_reader = GatedReader {
            inner: link_r,
            reads: 0,
            blocked_in_payload_tx: Some(blocked_tx),
        };
        let inf_reader = Arc::clone(&in_flight);
        let reader_thread = std::thread::spawn(move || {
            let res = reader_loop(gated_reader, inf_reader);
            let _ = reader_done_tx.send(res);
        });

        let link = Arc::new(Link::new(
            FailOnSecondWriteWriter {
                writes: 0,
                write1_seen_tx: Some(write1_tx),
            },
            0x0003_0001,
            UsbSpeed::High,
            Arc::clone(&in_flight),
        ));
        let (detach_tx, detach_rx) = channel();
        link.arm_detach_on_failure(Arc::new(move |why| {
            let _ = detach_tx.send(why.to_owned());
        }));

        let link_urb1 = Arc::clone(&link);
        let urb1_thread = std::thread::spawn(move || {
            let res = link_urb1.submit(0x81, true, [0; 8], &[], 8, 0);
            let _ = urb1_done_tx.send(res);
        });

        write1_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("first submit must complete its wire write");

        let mut hdr = Vec::with_capacity(48);
        for word in [RET_SUBMIT, 1, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0] {
            hdr.extend_from_slice(&word.to_be_bytes());
        }
        backend_w.write_all(&hdr).unwrap();
        backend_w.write_all(&[0xDE, 0xAD]).unwrap();

        blocked_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("reader must parse header and block inside payload read_exact");

        assert!(in_flight.lock().unwrap().pending.contains_key(&1));

        let write_err = link
            .submit(0x02, false, [0; 8], &[1, 2, 3, 4], 0, 0)
            .err()
            .expect("second submit must fail on broken writer");
        assert_eq!(write_err.kind(), io::ErrorKind::BrokenPipe);
        assert!(write_err.to_string().contains("backend write failed"));

        // Backend writer remains open with remaining 6 payload bytes still unsent: both URB 1 and
        // the process-detach callback must fire immediately without waiting for reader EOF.
        let urb1_err = urb1_done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("URB 1 caller must wake immediately when concurrent writer fails")
            .err()
            .expect("URB 1 must receive failure");
        assert!(
            urb1_err.to_string().contains("backend write failed"),
            "unexpected URB 1 error: {urb1_err}"
        );
        let detach_why = detach_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("writer failure must trigger detach callback while reader stays blocked");
        assert!(
            detach_why.contains("backend write failed"),
            "unexpected detach reason: {detach_why}"
        );
        {
            let inf = in_flight.lock().unwrap();
            assert!(inf.pending.is_empty());
            assert!(inf
                .dead_reason
                .as_deref()
                .is_some_and(|s| s.contains("backend write failed")));
        }

        // Sending the remaining payload bytes lets the reader unwind cleanly without firing detach again.
        backend_w
            .write_all(&[0xBE, 0xEF, 0x01, 0x02, 0x03, 0x04])
            .unwrap();
        let reader_err = reader_done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("reader thread must exit after payload completes")
            .unwrap_err();
        assert!(
            reader_err.contains("backend write failed"),
            "unexpected reader exit reason: {reader_err}"
        );
        assert!(
            detach_rx.try_recv().is_err(),
            "detach callback must fire at most once"
        );
        urb1_thread.join().unwrap();
        reader_thread.join().unwrap();

        // Scenario 2: truncated payload EOF while writer is healthy still wakes caller with error.
        let (link_w2, _backend_r2) = channel_pair();
        let (mut backend_w2, link_r2) = channel_pair();
        let inf2 = Arc::new(Mutex::new(InFlightUrbs::default()));
        let link2 = Arc::new(Link::new(
            link_w2,
            0x0003_0002,
            UsbSpeed::High,
            Arc::clone(&inf2),
        ));
        let (reader2_tx, reader2_rx) = channel();
        let inf2_r = Arc::clone(&inf2);
        let reader2_thread = std::thread::spawn(move || {
            let _ = reader2_tx.send(reader_loop(link_r2, inf2_r));
        });
        let (urb2_tx, urb2_rx) = channel();
        let urb2_thread = std::thread::spawn(move || {
            let _ = urb2_tx.send(link2.submit(0x81, true, [0; 8], &[], 8, 0));
        });
        while !inf2.lock().unwrap().pending.contains_key(&1) {
            std::thread::yield_now();
        }
        backend_w2.write_all(&hdr).unwrap();
        backend_w2.write_all(&[0x12, 0x34]).unwrap();
        drop(backend_w2);

        let eof_urb_err = urb2_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .err()
            .expect("truncated payload EOF must fail waiting URB");
        assert!(!eof_urb_err.to_string().is_empty());
        assert!(reader2_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .is_err());
        urb2_thread.join().unwrap();
        reader2_thread.join().unwrap();

        // Scenario 3: if writer failure precedes arm_detach_on_failure, arming fires immediately.
        struct AlwaysFailWriter;
        impl Write for AlwaysFailWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "early write failure",
                ))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let link3 = Link::new(
            AlwaysFailWriter,
            0x0003_0003,
            UsbSpeed::High,
            Arc::new(Mutex::new(InFlightUrbs::default())),
        );
        let early_err = link3
            .submit(0x02, false, [0; 8], &[1], 0, 0)
            .err()
            .expect("early write failure must return Err");
        assert!(early_err.to_string().contains("early write failure"));
        let (late_detach_tx, late_detach_rx) = channel();
        link3.arm_detach_on_failure(Arc::new(move |why| {
            let _ = late_detach_tx.send(why.to_owned());
        }));
        let late_why = late_detach_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("arm_detach_on_failure after stored dead_reason must fire immediately");
        assert!(late_why.contains("early write failure"));
    }

    #[test]
    fn enumerate_propagates_writer_failure_during_optional_strings_and_blocks_ready() {
        struct FailOnStringDescriptorWriter<W: Write> {
            inner: W,
            fail_str_idx: u8,
        }

        impl<W: Write> Write for FailOnStringDescriptorWriter<W> {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if buf.len() >= 48 && buf[41] == 6 && buf[43] == 3 && buf[42] == self.fail_str_idx {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        format!("backend write failed on string {}", self.fail_str_idx),
                    ));
                }
                self.inner.write(buf)
            }

            fn flush(&mut self) -> io::Result<()> {
                self.inner.flush()
            }
        }

        struct NoopDriver;
        impl DriverProcess for NoopDriver {
            fn stop(&mut self) {}
        }

        let dev_desc = [
            18u8, 1, 0x00, 0x02, 0, 0, 0, 64, 0x34, 0x12, 0x78, 0x56, 0x00, 0x01, 1, 2, 3, 1,
        ];
        let cfg_desc = [9u8, 2, 9, 0, 0, 1, 0, 0x80, 50];

        let read_cmd = |r: &mut ChannelReader| -> io::Result<(u32, u8, u8)> {
            let mut hdr = [0u8; 48];
            r.read_exact(&mut hdr)?;
            let seq = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
            Ok((seq, hdr[43], hdr[42]))
        };
        let send_ret = |w: &mut ChannelWriter, seq: u32, status: i32, payload: &[u8]| {
            let mut hdr = Vec::with_capacity(48 + payload.len());
            for word in [
                RET_SUBMIT,
                seq,
                0,
                0,
                0,
                status as u32,
                payload.len() as u32,
                0,
                0,
                0,
                0,
                0,
            ] {
                hdr.extend_from_slice(&word.to_be_bytes());
            }
            hdr.extend_from_slice(payload);
            w.write_all(&hdr).unwrap();
            w.flush().unwrap();
        };

        // Subcase A: device rejects language IDs and optional string descriptors with STALL over a
        // healthy link -> enumerate succeeds with None strings and readiness publishes "ok".
        {
            let (link_w, mut backend_r) = channel_pair();
            let (mut backend_w, link_r) = channel_pair();
            let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
            let lifecycle = Arc::new(ImporterLifecycle::<NoopDriver>::new(
                Arc::clone(&in_flight),
                String::new(),
            ));
            let inf_r = Arc::clone(&in_flight);
            let reader_thread = std::thread::spawn(move || reader_loop(link_r, inf_r));

            let backend = std::thread::spawn(move || {
                while let Ok((seq, desc_type, _desc_idx)) = read_cmd(&mut backend_r) {
                    match desc_type {
                        1 => send_ret(&mut backend_w, seq, 0, &dev_desc),
                        2 => send_ret(&mut backend_w, seq, 0, &cfg_desc),
                        3 => send_ret(&mut backend_w, seq, EPIPE, &[]),
                        other => panic!("unexpected descriptor type {other}"),
                    }
                }
            });

            let link = Link::new(link_w, 0x0004_0001, UsbSpeed::High, in_flight);
            let desc = enumerate(&link).expect("STALL on optional strings must still enumerate");
            assert_eq!(desc.manufacturer_str, None);
            assert_eq!(desc.product_str, None);
            assert_eq!(desc.serial_str, None);

            let recorded = Mutex::new(Vec::<String>::new());
            assert_eq!(
                lifecycle.publish_ready_with(|| {
                    recorded.lock().unwrap().push("ok".into());
                    Ok(())
                }),
                Ok(())
            );
            assert_eq!(*recorded.lock().unwrap(), vec!["ok".to_string()]);

            drop(link);
            let _ = reader_thread.join().unwrap();
            backend.join().unwrap();
        }

        // Subcase B: mandatory device + config succeed, then writer fails on optional string 3/1
        // -> enumerate fails, "ok" is blocked, and teardown writes "error ...".
        {
            let (link_w, mut backend_r) = channel_pair();
            let (mut backend_w, link_r) = channel_pair();
            let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
            let lifecycle = Arc::new(ImporterLifecycle::<NoopDriver>::new(
                Arc::clone(&in_flight),
                String::new(),
            ));
            let inf_r = Arc::clone(&in_flight);
            let reader_thread = std::thread::spawn(move || reader_loop(link_r, inf_r));

            let backend = std::thread::spawn(move || {
                while let Ok((seq, desc_type, desc_idx)) = read_cmd(&mut backend_r) {
                    match (desc_type, desc_idx) {
                        (1, 0) => send_ret(&mut backend_w, seq, 0, &dev_desc),
                        (3, 0) => send_ret(&mut backend_w, seq, 0, &[4, 3, 0x09, 0x04]),
                        (2, 0) => send_ret(&mut backend_w, seq, 0, &cfg_desc),
                        other => panic!("unexpected descriptor request {other:?}"),
                    }
                }
            });

            let link = Link::new(
                FailOnStringDescriptorWriter {
                    inner: link_w,
                    fail_str_idx: 1,
                },
                0x0004_0002,
                UsbSpeed::High,
                Arc::clone(&in_flight),
            );
            let recorded = Arc::new(Mutex::new(Vec::<String>::new()));
            let (cb_done_tx, cb_done_rx) = channel();
            let lc_cb = Arc::clone(&lifecycle);
            let recorded_cb = Arc::clone(&recorded);
            link.arm_detach_on_failure(Arc::new(move |why| {
                let recorded_err = Arc::clone(&recorded_cb);
                let res = lc_cb.terminate_with(why, |msg| {
                    recorded_err.lock().unwrap().push(format!("error {msg}"));
                });
                let _ = cb_done_tx.send(res);
            }));

            let err = enumerate(&link)
                .err()
                .expect("writer failure on optional string 3/1 must fail enumerate");
            assert!(err.to_string().contains("backend write failed on string 1"));
            let (is_owner, exit_code) = cb_done_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("writer failure during enumerate must invoke teardown callback");
            assert!(is_owner);
            assert_eq!(exit_code, 1);
            assert!(in_flight
                .lock()
                .unwrap()
                .dead_reason
                .as_deref()
                .is_some_and(|s| s.contains("backend write failed on string 1")));

            let ready_err = lifecycle
                .publish_ready_with(|| {
                    recorded.lock().unwrap().push("ok".into());
                    Ok(())
                })
                .unwrap_err();
            assert!(ready_err.contains("backend write failed on string 1"));
            let writes = recorded.lock().unwrap();
            assert_eq!(writes.len(), 1);
            assert!(writes[0].starts_with("error "));
            assert!(writes[0].contains("backend write failed on string 1"));

            drop(link);
            let _ = reader_thread.join().unwrap();
            backend.join().unwrap();
        }

        // Subcase C: writer failure on language IDs (3/0) is also propagated by enumerate.
        {
            let (link_w, mut backend_r) = channel_pair();
            let (mut backend_w, link_r) = channel_pair();
            let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
            let inf_r = Arc::clone(&in_flight);
            let reader_thread = std::thread::spawn(move || reader_loop(link_r, inf_r));

            let backend = std::thread::spawn(move || {
                while let Ok((seq, desc_type, _)) = read_cmd(&mut backend_r) {
                    assert_eq!(desc_type, 1);
                    send_ret(&mut backend_w, seq, 0, &dev_desc);
                }
            });

            let link = Link::new(
                FailOnStringDescriptorWriter {
                    inner: link_w,
                    fail_str_idx: 0,
                },
                0x0004_0003,
                UsbSpeed::High,
                Arc::clone(&in_flight),
            );
            let err = enumerate(&link)
                .err()
                .expect("writer failure on language IDs 3/0 must fail enumerate");
            assert!(err.to_string().contains("backend write failed on string 0"));

            drop(link);
            let _ = reader_thread.join().unwrap();
            backend.join().unwrap();
        }

        // Subcase D: enumerate succeeds, then reader EOF marks dead_reason before publish_ready_with
        // runs -> publish_ready_with rejects readiness and teardown writes "error ...", exit 1.
        {
            let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
            let lifecycle = ImporterLifecycle::<NoopDriver>::new(
                Arc::clone(&in_flight),
                String::new(),
            );
            let (_backend_w, link_r) = channel_pair();
            drop(_backend_w);
            let _ = reader_loop(link_r, Arc::clone(&in_flight));

            let state_writes = Mutex::new(Vec::<String>::new());
            let err = lifecycle
                .publish_ready_with(|| {
                    state_writes.lock().unwrap().push("ok".into());
                    Ok(())
                })
                .unwrap_err();
            assert!(!err.is_empty());
            assert!(state_writes.lock().unwrap().is_empty());

            let (is_owner, exit_code) = lifecycle.terminate_with(&err, |why| {
                state_writes.lock().unwrap().push(format!("error {why}"));
            });
            assert!(is_owner);
            assert_eq!(exit_code, 1);
            assert_eq!(state_writes.lock().unwrap().len(), 1);
            assert!(state_writes.lock().unwrap()[0].starts_with("error "));
        }
    }

    #[test]
    fn driver_spawn_paused_before_registration_is_stopped_by_reader_teardown_and_blocks_further_spawns() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct MockDriver {
            stopped: Arc<AtomicBool>,
            on_stop_tx: Option<Sender<()>>,
        }

        impl DriverProcess for MockDriver {
            fn stop(&mut self) {
                self.stopped.store(true, Ordering::SeqCst);
                if let Some(tx) = self.on_stop_tx.take() {
                    let _ = tx.send(());
                }
            }
        }

        let (link_w, _backend_r) = channel_pair();
        let (backend_w, link_r) = channel_pair();
        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        let lifecycle = Arc::new(ImporterLifecycle::<MockDriver>::new(
            Arc::clone(&in_flight),
            String::new(),
        ));
        let state_writes = Arc::new(Mutex::new(Vec::<String>::new()));

        let link = Link::new(
            link_w,
            0x0004_0010,
            UsbSpeed::High,
            Arc::clone(&in_flight),
        );
        let (teardown_done_tx, teardown_done_rx) = channel();
        {
            let lc = Arc::clone(&lifecycle);
            let sw = Arc::clone(&state_writes);
            link.arm_detach_on_failure(Arc::new(move |why| {
                let res = lc.terminate_with(why, |msg| {
                    sw.lock().unwrap().push(format!("error {msg}"));
                });
                let _ = teardown_done_tx.send(res);
            }));
        }

        // Pre-register driver0 so teardown has an existing driver to stop while waiting on driver1.
        let d0_stopped = Arc::new(AtomicBool::new(false));
        let (d0_stop_tx, d0_stop_rx) = channel();
        lifecycle
            .begin_driver_spawn()
            .unwrap()
            .register(MockDriver {
                stopped: Arc::clone(&d0_stopped),
                on_stop_tx: Some(d0_stop_tx),
            })
            .unwrap();

        let (spawned_tx, spawned_rx) = channel();
        let (resume_tx, resume_rx) = channel();
        let d1_stopped = Arc::new(AtomicBool::new(false));

        let startup = {
            let lc = Arc::clone(&lifecycle);
            let sw = Arc::clone(&state_writes);
            let d1_s = Arc::clone(&d1_stopped);
            std::thread::spawn(move || {
                let permit1 = lc.begin_driver_spawn().expect("startup phase allows spawn");
                let d1 = MockDriver {
                    stopped: d1_s,
                    on_stop_tx: None,
                };
                // Deterministic pause right after spawn succeeds and before registration.
                spawned_tx.send(()).unwrap();
                resume_rx.recv().unwrap();

                let reg_res = permit1.register(d1);
                assert!(reg_res.is_err(), "register after reader failure must fail and stop child");
                assert!(
                    lc.begin_driver_spawn().is_err(),
                    "further driver launches must be rejected once teardown started"
                );
                assert!(
                    lc.publish_ready_with(|| {
                        sw.lock().unwrap().push("ok".into());
                        Ok(())
                    })
                    .is_err(),
                    "readiness must fail after terminal teardown began"
                );
            })
        };

        spawned_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();

        let reader_thread = {
            let inf = Arc::clone(&in_flight);
            std::thread::spawn(move || reader_loop(link_r, inf))
        };
        drop(backend_w);

        // Reader EOF must stop driver0 promptly, yet hold teardown until permit1 finishes.
        d0_stop_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("reader teardown must stop existing driver0");
        assert!(d0_stopped.load(Ordering::SeqCst));
        assert!(
            teardown_done_rx.try_recv().is_err(),
            "teardown must wait for in-progress driver1 spawn before finishing"
        );
        assert!(!d1_stopped.load(Ordering::SeqCst));

        resume_tx.send(()).unwrap();
        let (is_owner, exit_code) = teardown_done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("teardown must finish once permit1 completes");
        assert!(is_owner);
        assert_eq!(exit_code, 1);
        assert!(d1_stopped.load(Ordering::SeqCst));

        startup.join().unwrap();
        let _ = reader_thread.join().unwrap();
        let writes = state_writes.lock().unwrap();
        assert_eq!(writes.len(), 1);
        assert!(writes[0].starts_with("error "));
    }

    #[test]
    fn publish_ready_holds_in_flight_across_write_blocking_concurrent_failure() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct MockDriver {
            stopped: Arc<AtomicBool>,
        }

        impl DriverProcess for MockDriver {
            fn stop(&mut self) {
                self.stopped.store(true, Ordering::SeqCst);
            }
        }

        let (link_w, _backend_r) = channel_pair();
        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        let lifecycle = Arc::new(ImporterLifecycle::<MockDriver>::new(
            Arc::clone(&in_flight),
            String::new(),
        ));
        let state_writes = Arc::new(Mutex::new(Vec::<String>::new()));

        let link = Link::new(link_w, 0x0005_0001, UsbSpeed::High, Arc::clone(&in_flight));
        let (teardown_done_tx, teardown_done_rx) = channel();
        {
            let lc = Arc::clone(&lifecycle);
            let sw = Arc::clone(&state_writes);
            link.arm_detach_on_failure(Arc::new(move |why| {
                let res = lc.terminate_with(why, |msg| {
                    sw.lock().unwrap().push(format!("error {msg}"));
                });
                let _ = teardown_done_tx.send(res);
            }));
        }

        let d0_stopped = Arc::new(AtomicBool::new(false));
        lifecycle
            .begin_driver_spawn()
            .unwrap()
            .register(MockDriver {
                stopped: Arc::clone(&d0_stopped),
            })
            .unwrap();

        let (entered_tx, entered_rx) = channel();
        let (resume_tx, resume_rx) = channel();
        let pub_thread = {
            let lc = Arc::clone(&lifecycle);
            let sw = Arc::clone(&state_writes);
            std::thread::spawn(move || {
                lc.publish_ready_with(|| {
                    entered_tx.send(()).unwrap();
                    resume_rx.recv().unwrap();
                    sw.lock().unwrap().push("ok summary".into());
                    Ok(())
                })
            })
        };

        entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("publish_ready_with must invoke write_ok after checking dead_reason");
        // Verify `in_flight` guard is explicitly held across readiness publication.
        assert!(
            in_flight.try_lock().is_err(),
            "in_flight mutex must stay locked across write_ok and Ready transition"
        );

        let (about_to_fail_tx, about_to_fail_rx) = channel();
        let (fail_done_tx, fail_done_rx) = channel();
        let fail_thread = {
            let inf = Arc::clone(&in_flight);
            std::thread::spawn(move || {
                about_to_fail_tx.send(()).unwrap();
                fail_all_and_notify(&inf, "reader EOF".into());
                let _ = fail_done_tx.send(());
            })
        };
        about_to_fail_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(
            fail_done_rx.try_recv().is_err(),
            "concurrent link failure must block until readiness publication completes"
        );

        resume_tx.send(()).unwrap();
        assert_eq!(pub_thread.join().unwrap(), Ok(()));
        fail_done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("concurrent link failure must proceed once Ready transition finishes");
        fail_thread.join().unwrap();

        let (is_owner, exit_code) = teardown_done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        assert!(is_owner);
        assert_eq!(exit_code, 0);
        assert!(d0_stopped.load(Ordering::SeqCst));
        let writes = state_writes.lock().unwrap();
        assert_eq!(*writes, vec!["ok summary".to_string()]);
    }

    #[test]
    fn publish_ready_write_failure_keeps_starting_stops_drivers_and_exits_error() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct MockDriver {
            stopped: Arc<AtomicBool>,
        }

        impl DriverProcess for MockDriver {
            fn stop(&mut self) {
                self.stopped.store(true, Ordering::SeqCst);
            }
        }

        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        let lifecycle = ImporterLifecycle::<MockDriver>::new(in_flight, String::new());
        let d0_stopped = Arc::new(AtomicBool::new(false));
        let d1_stopped = Arc::new(AtomicBool::new(false));
        lifecycle
            .begin_driver_spawn()
            .unwrap()
            .register(MockDriver {
                stopped: Arc::clone(&d0_stopped),
            })
            .unwrap();
        lifecycle
            .begin_driver_spawn()
            .unwrap()
            .register(MockDriver {
                stopped: Arc::clone(&d1_stopped),
            })
            .unwrap();

        let err = lifecycle
            .publish_ready_with(|| Err(io::Error::new(io::ErrorKind::PermissionDenied, "disk full")))
            .expect_err("write failure must prevent Ready transition");
        assert!(err.contains("disk full"), "unexpected error: {err}");
        assert!(!d0_stopped.load(Ordering::SeqCst));
        assert!(!d1_stopped.load(Ordering::SeqCst));

        let mut writes = Vec::new();
        let (is_owner, exit_code) = lifecycle.terminate_with(&err, |msg| {
            writes.push(format!("error {msg}"));
        });
        assert!(is_owner);
        assert_eq!(exit_code, 1);
        assert!(d0_stopped.load(Ordering::SeqCst));
        assert!(d1_stopped.load(Ordering::SeqCst));
        assert_eq!(writes.len(), 1);
        assert!(writes[0].starts_with("error "));
        assert!(writes[0].contains("disk full"));
    }

    #[test]
    fn driver_stdio_defaults_to_null_on_log_open_and_clone_failures() {
        struct TempFileGuard(std::path::PathBuf);
        impl Drop for TempFileGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let log_path = std::env::temp_dir().join(format!(
            "qubes-usb-import-stdio-test-{}.log",
            std::process::id()
        ));
        let _guard = TempFileGuard(log_path.clone());

        // 1. Log-open failure falls back to /dev/null on stdout & stderr.
        let mut c1 = Command::new("/bin/sh");
        c1.args([
            "-c",
            r#"p=$(readlink /proc/$$/fd/1); q=$(readlink /proc/$$/fd/2); [ "$p" = /dev/null ] && [ "$q" = /dev/null ]"#,
        ]);
        let res1 = configure_driver_stdio_with(
            &mut c1,
            || Err(io::Error::new(io::ErrorKind::PermissionDenied, "no log")),
            |_| unreachable!(),
        );
        assert_eq!(res1, DriverLogOutcome::NullFallback);
        assert!(c1.status().unwrap().success());

        // 2. Log-clone failure also falls back to /dev/null and does not leak to log file or stdout.
        let _ = std::fs::write(&log_path, b"");
        let mut c2 = Command::new("/bin/sh");
        c2.args([
            "-c",
            r#"p=$(readlink /proc/$$/fd/1); q=$(readlink /proc/$$/fd/2); [ "$p" = /dev/null ] && [ "$q" = /dev/null ] && printf x && printf y >&2"#,
        ]);
        let res2 = configure_driver_stdio_with(
            &mut c2,
            || OpenOptions::new().create(true).write(true).open(&log_path),
            |_| Err(io::Error::other("emfile")),
        );
        assert_eq!(res2, DriverLogOutcome::NullFallback);
        assert!(c2.status().unwrap().success());
        assert_eq!(std::fs::read(&log_path).unwrap(), b"");

        // 3. Successful open + clone redirects both stdout and stderr to the log file.
        let mut c3 = Command::new("/bin/sh");
        c3.args(["-c", "printf out; printf err >&2"]);
        let res3 = configure_driver_stdio_with(
            &mut c3,
            || OpenOptions::new().create(true).write(true).open(&log_path),
            |f| f.try_clone(),
        );
        assert_eq!(res3, DriverLogOutcome::Redirected);
        assert!(c3.status().unwrap().success());
        let logged = std::fs::read_to_string(&log_path).unwrap();
        assert!(logged.contains("out"), "logged={logged:?}");
        assert!(logged.contains("err"), "logged={logged:?}");
    }

    #[test]
    fn malformed_composite_descriptors_rejected_before_driver_launch_and_ready() {
        let mk_ep = |address: u8, attributes: u8, mps: u16| EndpDesc {
            kind: 5,
            address,
            attributes,
            max_packet_size: mps,
            interval: if attributes == 2 { 0 } else { 10 },
            ssc: None,
            sspc: None,
        };
        let mk_iface = |num: u8, alt: u8, class: u8, sub: u8, proto: u8, eps: &[EndpDesc]| IfDesc {
            kind: 4,
            number: num,
            alternate_setting: alt,
            class,
            sub_class: sub,
            protocol: proto,
            interface_str: None,
            endpoints: eps.iter().copied().collect(),
            unknown_descs: SmallVec::new(),
        };

        // 1. Raw configuration descriptor rejects duplicate (interface 0, alt 0) HID interfaces.
        let mut dup_raw = Vec::new();
        dup_raw.extend_from_slice(&[9, 2, 41, 0, 2, 1, 0, 0x80, 50]);
        dup_raw.extend_from_slice(&[9, 4, 0, 0, 1, 3, 1, 1, 0]);
        dup_raw.extend_from_slice(&[7, 5, 0x81, 3, 8, 0, 10]);
        dup_raw.extend_from_slice(&[9, 4, 0, 0, 1, 3, 1, 2, 0]);
        dup_raw.extend_from_slice(&[7, 5, 0x82, 3, 8, 0, 10]);
        assert!(
            parse_config_descriptor_bytes(&dup_raw).is_err(),
            "duplicate (interface, alternate) must be rejected"
        );

        // 2. Declared bNumInterfaces mismatch (fewer or more than actual) is rejected.
        let mut missing_iface = vec![9, 2, 25, 0, 2, 1, 0, 0x80, 50];
        missing_iface.extend_from_slice(&[9, 4, 0, 0, 1, 3, 1, 1, 0]);
        missing_iface.extend_from_slice(&[7, 5, 0x81, 3, 8, 0, 10]);
        assert!(parse_config_descriptor_bytes(&missing_iface).is_err());

        let mut extra_iface = vec![9, 2, 41, 0, 1, 1, 0, 0x80, 50];
        extra_iface.extend_from_slice(&[9, 4, 0, 0, 1, 3, 1, 1, 0]);
        extra_iface.extend_from_slice(&[7, 5, 0x81, 3, 8, 0, 10]);
        extra_iface.extend_from_slice(&[9, 4, 1, 0, 1, 8, 6, 0x50, 0]);
        extra_iface.extend_from_slice(&[7, 5, 0x82, 2, 0x00, 0x02, 0]);
        assert!(parse_config_descriptor_bytes(&extra_iface).is_err());

        // 3. Declared bNumEndpoints mismatch is rejected.
        let mut bad_ep_count = vec![9, 2, 25, 0, 1, 1, 0, 0x80, 50];
        bad_ep_count.extend_from_slice(&[9, 4, 0, 0, 2, 8, 6, 0x50, 0]);
        bad_ep_count.extend_from_slice(&[7, 5, 0x81, 2, 0x00, 0x02, 0]);
        assert!(parse_config_descriptor_bytes(&bad_ep_count).is_err());

        // 4. Valid composite HID (with 0x21 HID descriptor) + Mass Storage config parses cleanly.
        let mut valid_composite = vec![9, 2, 57, 0, 2, 1, 0, 0x80, 50];
        valid_composite.extend_from_slice(&[9, 4, 0, 0, 1, 3, 1, 1, 0]);
        valid_composite.extend_from_slice(&[9, 0x21, 0x11, 0x01, 0, 1, 0x22, 63, 0]);
        valid_composite.extend_from_slice(&[7, 5, 0x81, 3, 8, 0, 10]);
        valid_composite.extend_from_slice(&[9, 4, 1, 0, 2, 8, 6, 0x50, 0]);
        valid_composite.extend_from_slice(&[7, 5, 0x82, 2, 0x00, 0x02, 0]);
        valid_composite.extend_from_slice(&[7, 5, 0x03, 2, 0x00, 0x02, 0]);
        let valid_conf = parse_config_descriptor_bytes(&valid_composite).unwrap();
        assert_eq!(valid_conf.interface_descs.len(), 2);

        // 5. Startup flow rejects duplicate/colliding composite configs with zero driver spawns
        //    and exits error without writing "ok".
        struct NoopDriver;
        impl DriverProcess for NoopDriver {
            fn stop(&mut self) {}
        }

        let dup_dev = DevDesc {
            kind: 1,
            usb: 0x0200,
            class: 0,
            sub_class: 0,
            protocol: 0,
            packet_size: 64,
            vendor: 0x1234,
            product: 0x5678,
            release: 0x0100,
            manufacturer_str: None,
            product_str: None,
            serial_str: None,
            config_descs: smallvec::smallvec![ConfDesc {
                kind: 2,
                configuration_value: 1,
                configuration: None,
                attributes: 0x80,
                max_power: 50,
                interface_descs: smallvec::smallvec![
                    mk_iface(0, 0, 3, 1, 1, &[mk_ep(0x81, 3, 8)]),
                    mk_iface(0, 0, 3, 1, 2, &[mk_ep(0x82, 3, 8)]),
                ],
                unknown_descs: SmallVec::new(),
            }],
        };
        let colliding_dci_dev = DevDesc {
            kind: 1,
            usb: 0x0200,
            class: 0,
            sub_class: 0,
            protocol: 0,
            packet_size: 64,
            vendor: 0x1234,
            product: 0x5679,
            release: 0x0100,
            manufacturer_str: None,
            product_str: None,
            serial_str: None,
            config_descs: smallvec::smallvec![ConfDesc {
                kind: 2,
                configuration_value: 1,
                configuration: None,
                attributes: 0x80,
                max_power: 50,
                interface_descs: smallvec::smallvec![
                    mk_iface(0, 0, 3, 1, 1, &[mk_ep(0x81, 3, 8)]),
                    mk_iface(1, 0, 8, 6, 0x50, &[mk_ep(0x81, 2, 512), mk_ep(0x02, 2, 512)]),
                ],
                unknown_descs: SmallVec::new(),
            }],
        };

        for malformed in [&dup_dev, &colliding_dci_dev] {
            let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
            let lifecycle = ImporterLifecycle::<NoopDriver>::new(in_flight, String::new());
            let mut spawn_count = 0usize;
            let mut writes = Vec::new();
            let err = match startup_driver_interfaces(malformed) {
                Ok((_cfg, ifaces)) => {
                    for _iface in ifaces {
                        spawn_count += 1;
                    }
                    lifecycle
                        .publish_ready_with(|| {
                            writes.push("ok".into());
                            Ok(())
                        })
                        .unwrap_err()
                }
                Err(why) => why,
            };
            assert_eq!(spawn_count, 0, "malformed config must launch zero drivers");
            let (is_owner, exit_code) = lifecycle.terminate_with(&err, |msg| {
                writes.push(format!("error {msg}"));
            });
            assert!(is_owner);
            assert_eq!(exit_code, 1);
            assert_eq!(writes.len(), 1);
            assert!(writes[0].starts_with("error "));
        }
    }

    #[test]
    fn atomic_state_publish_partial_write_never_exposes_ok_and_stops_drivers() {
        use std::sync::atomic::AtomicBool;

        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        struct MockDriver {
            stopped: Arc<AtomicBool>,
        }
        impl DriverProcess for MockDriver {
            fn stop(&mut self) {
                self.stopped.store(true, Ordering::SeqCst);
            }
        }

        struct PartialFailWriter {
            file: File,
            prefix_written: bool,
            target_path: PathBuf,
        }
        impl Write for PartialFailWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if !self.prefix_written {
                    self.prefix_written = true;
                    let prefix_len = buf.len().min(3);
                    self.file.write_all(&buf[..prefix_len])?;
                    self.file.flush()?;
                    assert!(
                        std::fs::read_to_string(&self.target_path).is_err(),
                        "attach reader must not see partial temp prefix on public state path"
                    );
                    return Ok(prefix_len);
                }
                Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "partial state write failed",
                ))
            }

            fn flush(&mut self) -> io::Result<()> {
                self.file.flush()
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "qubes-usb-import-atomic-state-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TempDirGuard(dir.clone());
        let state_path = dir.join("usb-import.state");

        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        let lifecycle = ImporterLifecycle::<MockDriver>::new(
            in_flight,
            state_path.to_string_lossy().into_owned(),
        );
        let d0_stopped = Arc::new(AtomicBool::new(false));
        lifecycle
            .begin_driver_spawn()
            .unwrap()
            .register(MockDriver {
                stopped: Arc::clone(&d0_stopped),
            })
            .unwrap();

        let err = lifecycle
            .publish_ready_with(|| {
                write_state_file_atomic_with(
                    &state_path,
                    "ok usb.qubes-test 1234:5678\n",
                    |tmp| {
                        let f = OpenOptions::new().write(true).create_new(true).open(tmp)?;
                        Ok(PartialFailWriter {
                            file: f,
                            prefix_written: false,
                            target_path: state_path.clone(),
                        })
                    },
                    |src, dst| std::fs::rename(src, dst),
                )
            })
            .expect_err("partial write failure must fail readiness publication");
        assert!(err.contains("partial state write failed"), "err={err}");
        assert!(
            std::fs::read_to_string(&state_path).is_err(),
            "public state file must remain absent after partial write failure"
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

        let (is_owner, exit_code) = lifecycle.terminate_with(&err, |msg| {
            write_state_file_atomic(&state_path, &format!("error {msg}\n")).unwrap();
        });
        assert!(is_owner);
        assert_eq!(exit_code, 1);
        assert!(d0_stopped.load(Ordering::SeqCst));
        let recorded = std::fs::read_to_string(&state_path).unwrap();
        assert!(recorded.starts_with("error "));
        assert!(recorded.contains("partial state write failed"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

        write_state_file_atomic(&state_path, "ok final\n").unwrap();
        assert_eq!(std::fs::read_to_string(&state_path).unwrap(), "ok final\n");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[test]
    fn invalid_device_header_and_zero_configs_block_scheme_launch_and_ready() {
        struct NoopDriver;
        impl DriverProcess for NoopDriver {
            fn stop(&mut self) {}
        }

        let valid_dev = [
            18u8, 1, 0x00, 0x02, 0, 0, 0, 64, 0x34, 0x12, 0x78, 0x56, 0x00, 0x01, 0, 0, 0, 1,
        ];
        assert!(validate_device_descriptor_bytes(&valid_dev).is_ok());

        // Short descriptor, bad bLength, bad bDescriptorType, and zero bNumConfigurations fail.
        assert!(validate_device_descriptor_bytes(&valid_dev[..17]).is_err());
        let mut bad_len_17 = valid_dev;
        bad_len_17[0] = 17;
        assert!(validate_device_descriptor_bytes(&bad_len_17).is_err());
        let mut bad_len_19 = valid_dev;
        bad_len_19[0] = 19;
        assert!(validate_device_descriptor_bytes(&bad_len_19).is_err());
        let mut bad_type = valid_dev;
        bad_type[1] = 2;
        assert!(validate_device_descriptor_bytes(&bad_type).is_err());
        let mut zero_cfg = valid_dev;
        zero_cfg[17] = 0;
        assert!(validate_device_descriptor_bytes(&zero_cfg).is_err());

        // End-to-end enumerate rejects zero configurations and invalid descriptor type on wire.
        let read_cmd = |r: &mut ChannelReader| -> io::Result<u32> {
            let mut hdr = [0u8; 48];
            r.read_exact(&mut hdr)?;
            Ok(u32::from_be_bytes(hdr[4..8].try_into().unwrap()))
        };
        let send_ret = |w: &mut ChannelWriter, seq: u32, payload: &[u8]| {
            let mut hdr = Vec::with_capacity(48 + payload.len());
            for word in [
                RET_SUBMIT,
                seq,
                0,
                0,
                0,
                0,
                payload.len() as u32,
                0,
                0,
                0,
                0,
                0,
            ] {
                hdr.extend_from_slice(&word.to_be_bytes());
            }
            hdr.extend_from_slice(payload);
            w.write_all(&hdr).unwrap();
            w.flush().unwrap();
        };

        for wire_dev in [zero_cfg, bad_type] {
            let (link_w, mut backend_r) = channel_pair();
            let (mut backend_w, link_r) = channel_pair();
            let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
            let inf_r = Arc::clone(&in_flight);
            let reader_thread = std::thread::spawn(move || reader_loop(link_r, inf_r));
            let backend = std::thread::spawn(move || {
                while let Ok(seq) = read_cmd(&mut backend_r) {
                    send_ret(&mut backend_w, seq, &wire_dev);
                }
            });
            let link = Link::new(link_w, 0x0005_0010, UsbSpeed::High, in_flight);
            assert!(
                enumerate(&link).is_err(),
                "invalid device descriptor header or 0 configs must fail enumerate"
            );
            drop(link);
            let _ = reader_thread.join().unwrap();
            backend.join().unwrap();
        }

        // Startup gate blocks scheme registration, driver launches, and readiness on 0 configs
        // and non-device descriptors.
        let empty_cfg_dev = DevDesc {
            kind: 1,
            usb: 0x0200,
            class: 0,
            sub_class: 0,
            protocol: 0,
            packet_size: 64,
            vendor: 0x1234,
            product: 0x567A,
            release: 0x0100,
            manufacturer_str: None,
            product_str: None,
            serial_str: None,
            config_descs: SmallVec::new(),
        };
        let wrong_kind_dev = DevDesc {
            kind: 2,
            ..empty_cfg_dev.clone()
        };
        for invalid_desc in [&empty_cfg_dev, &wrong_kind_dev] {
            let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
            let lifecycle = ImporterLifecycle::<NoopDriver>::new(in_flight, String::new());
            let mut scheme_registered = false;
            let mut spawn_count = 0usize;
            let mut writes = Vec::new();
            let err = match prepare_and_register_startup(invalid_desc, || {
                scheme_registered = true;
                Ok(())
            }) {
                Ok((_cfg, ifaces)) => {
                    for _iface in ifaces {
                        spawn_count += 1;
                    }
                    lifecycle
                        .publish_ready_with(|| {
                            writes.push("ok".into());
                            Ok(())
                        })
                        .unwrap_err()
                }
                Err(why) => why,
            };
            assert!(!scheme_registered, "scheme must never be registered");
            assert_eq!(spawn_count, 0, "no driver may be launched");
            let (is_owner, exit_code) = lifecycle.terminate_with(&err, |msg| {
                writes.push(format!("error {msg}"));
            });
            assert!(is_owner);
            assert_eq!(exit_code, 1);
            assert_eq!(writes.len(), 1);
            assert!(writes[0].starts_with("error "));
        }
    }

    #[test]
    fn thread_spawn_failures_route_to_lifecycle_teardown_stopping_registered_drivers() {
        use std::sync::atomic::AtomicBool;

        struct MockDriver {
            stopped: Arc<AtomicBool>,
        }
        impl DriverProcess for MockDriver {
            fn stop(&mut self) {
                self.stopped.store(true, Ordering::SeqCst);
            }
        }

        // Case 1: reader thread spawn failure routes to lifecycle teardown and writes "error ...".
        {
            let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
            let lifecycle = ImporterLifecycle::<MockDriver>::new(in_flight, String::new());
            let err = start_reader_thread_with(
                |_name, _job| Err(io::Error::new(io::ErrorKind::WouldBlock, "thread limit")),
                || {},
            )
            .expect_err("reader spawn failure must return Err instead of panicking");
            let mut writes = Vec::new();
            let (is_owner, exit_code) = lifecycle.terminate_with(&err, |msg| {
                writes.push(format!("error {msg}"));
            });
            assert!(is_owner);
            assert_eq!(exit_code, 1);
            assert_eq!(writes.len(), 1);
            assert!(writes[0].contains("reader thread"));
        }

        // Case 2: monitor thread spawn failure AFTER child registration stops all registered
        // children via lifecycle teardown and exits with error without writing "ok".
        {
            let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
            let lifecycle = ImporterLifecycle::<MockDriver>::new(in_flight, String::new());
            let d0_stopped = Arc::new(AtomicBool::new(false));
            let d1_stopped = Arc::new(AtomicBool::new(false));

            lifecycle
                .begin_driver_spawn()
                .unwrap()
                .register(MockDriver {
                    stopped: Arc::clone(&d0_stopped),
                })
                .unwrap();

            let d1_clone = Arc::clone(&d1_stopped);
            let err = spawn_driver_with_monitor(
                &lifecycle,
                "usbscsid",
                move || Ok(MockDriver { stopped: d1_clone }),
                || Err(io::Error::new(io::ErrorKind::WouldBlock, "EAGAIN")),
            )
            .expect_err("monitor spawn failure must propagate error cleanly");
            assert!(err.contains("usbscsid"));
            assert!(
                !d1_stopped.load(Ordering::SeqCst),
                "registered child awaits unified lifecycle teardown"
            );

            let mut writes = Vec::new();
            let (is_owner, exit_code) = lifecycle.terminate_with(&err, |msg| {
                writes.push(format!("error {msg}"));
            });
            assert!(is_owner);
            assert_eq!(exit_code, 1);
            assert!(d0_stopped.load(Ordering::SeqCst));
            assert!(d1_stopped.load(Ordering::SeqCst));
            assert_eq!(writes.len(), 1);
            assert!(writes[0].starts_with("error "));
            assert!(writes[0].contains("readiness monitor thread"));
        }
    }

    #[test]
    fn chunked_descriptor_reads_share_arc_across_concurrent_readers_and_endpoint_ops() {
        let ep_in = EndpDesc {
            kind: 5,
            address: 0x81,
            attributes: 2,
            max_packet_size: 512,
            interval: 0,
            ssc: None,
            sspc: None,
        };
        let ep_out = EndpDesc {
            kind: 5,
            address: 0x02,
            attributes: 2,
            max_packet_size: 512,
            interval: 0,
            ssc: None,
            sspc: None,
        };
        // Large serialized payload (> 400 KiB -> 7+ 64 KiB read chunks + EOF).
        let big_extra = UnknownDesc {
            len: 255,
            kind: 0x21,
            all_bytes: vec![0xAB; 100 * 1024],
        };
        let dev = DevDesc {
            kind: 1,
            usb: 0x0200,
            class: 0,
            sub_class: 0,
            protocol: 0,
            packet_size: 64,
            vendor: 0x1234,
            product: 0x567B,
            release: 0x0100,
            manufacturer_str: None,
            product_str: None,
            serial_str: None,
            config_descs: smallvec::smallvec![ConfDesc {
                kind: 2,
                configuration_value: 1,
                configuration: None,
                attributes: 0x80,
                max_power: 50,
                interface_descs: smallvec::smallvec![IfDesc {
                    kind: 4,
                    number: 0,
                    alternate_setting: 0,
                    class: 8,
                    sub_class: 6,
                    protocol: 0x50,
                    interface_str: None,
                    endpoints: smallvec::smallvec![ep_in, ep_out],
                    unknown_descs: smallvec::smallvec![big_extra],
                }],
                unknown_descs: SmallVec::new(),
            }],
        };

        let (link_w, mut backend_r) = channel_pair();
        let (mut backend_w, link_r) = channel_pair();
        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        {
            let inf = Arc::clone(&in_flight);
            std::thread::spawn(move || {
                let _ = reader_loop(link_r, inf);
            });
        }
        let link = Arc::new(Link::new(link_w, 0x0006_0001, UsbSpeed::High, in_flight));
        let desc_json = serde_json::to_vec(&dev).unwrap();
        assert!(
            desc_json.len() > 256 * 1024,
            "test expects multi-chunk descriptor JSON (>256 KiB), got {}",
            desc_json.len()
        );
        let expected_json = desc_json.clone();
        let usb = Arc::new(Usb::new("usb.qubes-arc-test".into(), link, dev, desc_json));

        let backend = std::thread::spawn(move || {
            let mut hdr = [0u8; 48];
            backend_r.read_exact(&mut hdr).unwrap();
            let seq = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
            assert_eq!(hdr[41], 9); // SET_CONFIGURATION(1)
            let mut ret = Vec::with_capacity(48);
            for word in [RET_SUBMIT, seq, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0] {
                ret.extend_from_slice(&word.to_be_bytes());
            }
            backend_w.write_all(&ret).unwrap();
            backend_w.flush().unwrap();
        });

        let root_fd = usb.scheme_root_handle().unwrap();
        let port_fd = usb.open_handle(root_fd, "port1", 0).unwrap();

        // Dynamic `endpoints` listing still snapshots per open across configure().
        let eps_before_fd = usb.open_handle(port_fd, "endpoints", 0).unwrap();
        usb.configure(&ConfigureEndpointsReq {
            config_desc: 1,
            interface_desc: None,
            alternate_setting: None,
            hub_ports: None,
        })
        .unwrap();
        let eps_after_fd = usb.open_handle(port_fd, "endpoints", 0).unwrap();

        let read_all_chunks = |fd: usize, chunk_len: usize| -> Vec<u8> {
            let mut out = Vec::new();
            let mut buf = vec![0u8; chunk_len];
            let mut off = 0u64;
            loop {
                let n = usb.read_handle(fd, &mut buf, off).unwrap();
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..n]);
                off += n as u64;
            }
            out
        };
        assert_eq!(read_all_chunks(eps_before_fd, 4), b"");
        assert_eq!(read_all_chunks(eps_after_fd, 2), b"1\n2\n");

        // Descriptor handles share the exact backing allocation with `usb.desc_json`.
        let desc_fd1 = usb.open_handle(port_fd, "descriptors", 0).unwrap();
        let desc_fd2 = usb.open_handle(port_fd, "descriptors", 0).unwrap();
        {
            let st = usb.state.lock().unwrap();
            let Handle::Desc(ref arc1) = st.handles[&desc_fd1] else {
                panic!("expected Handle::Desc for desc_fd1");
            };
            let Handle::Desc(ref arc2) = st.handles[&desc_fd2] else {
                panic!("expected Handle::Desc for desc_fd2");
            };
            assert!(Arc::ptr_eq(arc1, &usb.desc_json));
            assert!(Arc::ptr_eq(arc2, &usb.desc_json));
        }

        let mut stat = Stat::default();
        usb.fstat_handle(desc_fd1, &mut stat).unwrap();
        assert_eq!(stat.st_size, expected_json.len() as u64);

        // Read both large descriptor handles concurrently in 64 KiB chunks while another thread
        // issues unrelated endpoint control status checks.
        let read_desc_thread = |fd: usize| {
            let usb_c = Arc::clone(&usb);
            std::thread::spawn(move || {
                let mut got = Vec::new();
                let mut buf = vec![0u8; 64 * 1024];
                let mut off = 0u64;
                loop {
                    let n = usb_c.read_handle(fd, &mut buf, off).unwrap();
                    if n == 0 {
                        break;
                    }
                    got.extend_from_slice(&buf[..n]);
                    off += n as u64;
                }
                got
            })
        };
        let t1 = read_desc_thread(desc_fd1);
        let t2 = read_desc_thread(desc_fd2);
        let t_ep = {
            let usb_c = Arc::clone(&usb);
            std::thread::spawn(move || {
                let ep_ctl = usb_c.open_handle(port_fd, "endpoints/1/ctl", 0).unwrap();
                let status_req = serde_json::to_vec(&XhciEndpCtlReq::Status).unwrap();
                let mut res_buf = [0u8; 128];
                for _ in 0..32 {
                    assert_eq!(
                        usb_c.write_handle(ep_ctl, &status_req).unwrap(),
                        status_req.len()
                    );
                    let n = usb_c.read_handle(ep_ctl, &mut res_buf, 0).unwrap();
                    let res: XhciEndpCtlRes = serde_json::from_slice(&res_buf[..n]).unwrap();
                    assert!(matches!(res, XhciEndpCtlRes::Status(EndpointStatus::Enabled)));
                }
            })
        };

        assert_eq!(t1.join().unwrap(), expected_json);
        assert_eq!(t2.join().unwrap(), expected_json);
        t_ep.join().unwrap();
        backend.join().unwrap();
    }

    #[test]
    fn qubes_endpoint_exclusive_sessions_isolate_handles_and_retire_on_close() {
        let ep_in = EndpDesc {
            kind: 5,
            address: 0x81,
            attributes: 2,
            max_packet_size: 512,
            interval: 0,
            ssc: None,
            sspc: None,
        };
        let ep_out = EndpDesc {
            kind: 5,
            address: 0x01,
            attributes: 2,
            max_packet_size: 512,
            interval: 0,
            ssc: None,
            sspc: None,
        };
        let dev = DevDesc {
            kind: 1,
            usb: 0x0200,
            class: 0,
            sub_class: 0,
            protocol: 0,
            packet_size: 64,
            vendor: 0x1234,
            product: 0x567C,
            release: 0x0100,
            manufacturer_str: None,
            product_str: None,
            serial_str: None,
            config_descs: smallvec::smallvec![ConfDesc {
                kind: 2,
                configuration_value: 1,
                configuration: None,
                attributes: 0x80,
                max_power: 50,
                interface_descs: smallvec::smallvec![IfDesc {
                    kind: 4,
                    number: 0,
                    alternate_setting: 0,
                    class: 8,
                    sub_class: 6,
                    protocol: 0x50,
                    interface_str: None,
                    endpoints: smallvec::smallvec![ep_in, ep_out],
                    unknown_descs: SmallVec::new(),
                }],
                unknown_descs: SmallVec::new(),
            }],
        };

        let (link_w, mut backend_r) = channel_pair();
        let (mut backend_w, link_r) = channel_pair();
        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        {
            let inf = Arc::clone(&in_flight);
            std::thread::spawn(move || {
                let _ = reader_loop(link_r, inf);
            });
        }
        let link = Arc::new(Link::new(link_w, 0x0007_0001, UsbSpeed::High, in_flight));
        let desc_json = serde_json::to_vec(&dev).unwrap();
        let usb = Arc::new(Usb::new("usb.qubes-session-test".into(), link, dev, desc_json));

        let (in_started_tx, in_started_rx) = std::sync::mpsc::channel::<()>();
        let (allow_stall_tx, allow_stall_rx) = std::sync::mpsc::channel::<()>();
        let backend = std::thread::spawn(move || {
            fn reply_ret<W: Write>(w: &mut W, seq: u32, status: i32, data: &[u8]) {
                let mut ret = Vec::with_capacity(48 + data.len());
                for word in [
                    RET_SUBMIT,
                    seq,
                    0,
                    0,
                    0,
                    status as u32,
                    data.len() as u32,
                    0,
                    0,
                    0,
                    0,
                    0,
                ] {
                    ret.extend_from_slice(&word.to_be_bytes());
                }
                ret.extend_from_slice(data);
                w.write_all(&ret).unwrap();
                w.flush().unwrap();
            }

            fn read_submit<R: Read>(r: &mut R) -> (u32, u8, u8, u32) {
                let mut hdr = [0u8; 48];
                r.read_exact(&mut hdr).unwrap();
                let seq = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
                let ep = hdr[19];
                let bm_req = hdr[40];
                let b_req = hdr[41];
                let len = u32::from_be_bytes(hdr[24..28].try_into().unwrap());
                let dir = u32::from_be_bytes(hdr[12..16].try_into().unwrap());
                if dir == 0 && len > 0 {
                    let mut out_buf = vec![0u8; len as usize];
                    r.read_exact(&mut out_buf).unwrap();
                }
                (seq, ep, if bm_req == 0 && b_req == 9 { 9 } else { b_req }, len)
            }

            // 1. SET_CONFIGURATION(1)
            let (seq1, _, req1, _) = read_submit(&mut backend_r);
            assert_eq!(req1, 9);
            reply_ret(&mut backend_w, seq1, 0, &[]);

            // 2. Client 1's unread IN transfer (ep 1) -> 4 bytes
            let (seq2, ep2, _, _) = read_submit(&mut backend_r);
            assert_eq!(ep2, 1);
            reply_ret(&mut backend_w, seq2, 0, b"c1ok");

            // 3. Client 1's blocked IN transfer (ep 1) -> signal start, wait until Client 1 closes
            //    handles (emitting CMD_UNLINK), consume CMD_UNLINK BEFORE sending RET_SUBMIT(EPIPE),
            //    then acknowledge RET_UNLINK(0).
            let (seq3, ep3, _, _) = read_submit(&mut backend_r);
            assert_eq!(ep3, 1);
            in_started_tx.send(()).unwrap();
            allow_stall_rx.recv().unwrap();

            let mut unlink_hdr = [0u8; 48];
            backend_r.read_exact(&mut unlink_hdr).unwrap();
            assert_eq!(
                u32::from_be_bytes(unlink_hdr[0..4].try_into().unwrap()),
                CMD_UNLINK
            );
            let unlink_seq = u32::from_be_bytes(unlink_hdr[4..8].try_into().unwrap());
            let unlink_target = u32::from_be_bytes(unlink_hdr[20..24].try_into().unwrap());
            assert_eq!(unlink_target, seq3);

            reply_ret(&mut backend_w, seq3, EPIPE, &[]);
            let mut unlink_ret = Vec::with_capacity(48);
            for word in [RET_UNLINK, unlink_seq, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0] {
                unlink_ret.extend_from_slice(&word.to_be_bytes());
            }
            backend_w.write_all(&unlink_ret).unwrap();
            backend_w.flush().unwrap();

            // 4. Client 2 Reset (CLEAR_FEATURE(ENDPOINT_HALT)) on ep0
            let (seq4, _, req4, _) = read_submit(&mut backend_r);
            assert_eq!(req4, 1);
            reply_ret(&mut backend_w, seq4, 0, &[]);

            // 5. Client 2 clean IN transfer (ep 1) -> 4 bytes
            let (seq5, ep5, _, _) = read_submit(&mut backend_r);
            assert_eq!(ep5, 1);
            reply_ret(&mut backend_w, seq5, 0, b"c2ok");
        });

        let root_fd = usb.scheme_root_handle().unwrap();
        let port_fd1 = usb.open_handle(root_fd, "port1", 0).unwrap();
        let port_fd2 = usb.open_handle(root_fd, "port1", 0).unwrap();
        usb.configure(&ConfigureEndpointsReq {
            config_desc: 1,
            interface_desc: None,
            alternate_setting: None,
            hub_ports: None,
        })
        .unwrap();

        let in_req = serde_json::to_vec(&XhciEndpCtlReq::Transfer {
            direction: XhciEndpCtlDirection::In,
            count: 4,
        })
        .unwrap();
        let status_req = serde_json::to_vec(&XhciEndpCtlReq::Status).unwrap();
        let reset_req =
            serde_json::to_vec(&XhciEndpCtlReq::Reset { no_clear_feature: false }).unwrap();
        let mut ctl_buf = [0u8; 256];
        let mut data_buf = [0u8; 4];

        // 1. Client 1 opens ctl1 -> Client 2 gets EBUSY on both ctl & data; Client 1 opens data1
        // on port_fd1 and duplicate opens on port_fd1 also return EBUSY without advancing state.
        let ctl1 = usb.open_handle(port_fd1, "endpoints/1/ctl", 0).unwrap();
        assert_eq!(
            usb.open_handle(port_fd2, "endpoints/1/ctl", 0),
            Err(Error::new(EBUSY))
        );
        assert_eq!(
            usb.open_handle(port_fd2, "endpoints/1/data", 0),
            Err(Error::new(EBUSY))
        );
        assert_eq!(
            usb.open_handle(port_fd1, "endpoints/1/ctl", 0),
            Err(Error::new(EBUSY))
        );
        let data1 = usb.open_handle(port_fd1, "endpoints/1/data", 0).unwrap();
        assert_eq!(
            usb.open_handle(port_fd1, "endpoints/1/data", 0),
            Err(Error::new(EBUSY))
        );

        // 2. Start IN transfer (WaitingForDataPipe), close ctl1 -> transaction retires (data1
        // read fails EBADF), and Client 2 still gets EBUSY until data1 is closed.
        assert_eq!(usb.write_handle(ctl1, &in_req), Ok(in_req.len()));
        usb.close_handle(ctl1);
        assert_eq!(usb.read_handle(ctl1, &mut ctl_buf, 0), Err(Error::new(EBADF)));
        assert_eq!(
            usb.open_handle(port_fd1, "endpoints/1/ctl", 0),
            Err(Error::new(EBUSY))
        );
        assert_eq!(
            usb.open_handle(port_fd2, "endpoints/1/ctl", 0),
            Err(Error::new(EBUSY))
        );
        assert_eq!(
            usb.read_handle(data1, &mut data_buf, 0),
            Err(Error::new(EBADF))
        );
        usb.close_handle(data1);

        // 3. Client 1 opens (ctl1b, data1b), completes IN transfer leaving WaitingForTransferResult
        // unread, and closes both -> Client 2 opens (ctl2, data2) and sees Idle (not c1ok's result!).
        let ctl1b = usb.open_handle(port_fd1, "endpoints/1/ctl", 0).unwrap();
        let data1b = usb.open_handle(port_fd1, "endpoints/1/data", 0).unwrap();
        assert_eq!(usb.write_handle(ctl1b, &in_req), Ok(in_req.len()));
        assert_eq!(usb.read_handle(data1b, &mut data_buf, 0), Ok(4));
        assert_eq!(&data_buf, b"c1ok");
        usb.close_handle(ctl1b);
        usb.close_handle(data1b);

        let ctl2 = usb.open_handle(port_fd2, "endpoints/1/ctl", 0).unwrap();
        let data2 = usb.open_handle(port_fd2, "endpoints/1/data", 0).unwrap();
        let n = usb.read_handle(ctl2, &mut ctl_buf, 0).unwrap();
        let res2: XhciEndpCtlRes = serde_json::from_slice(&ctl_buf[..n]).unwrap();
        assert!(matches!(res2, XhciEndpCtlRes::Idle));
        usb.close_handle(ctl2);
        usb.close_handle(data2);

        // 4. Client 1 starts a blocked IN URB, closes (ctl1c, data1c) while in flight -> Client 2
        // gets EBUSY until backend replies EPIPE; abandoned result is discarded (if_state==Init,
        // halted==true preserved), then Client 2 inspects Halted, resets, and completes cleanly.
        let ctl1c = usb.open_handle(port_fd1, "endpoints/1/ctl", 0).unwrap();
        let data1c = usb.open_handle(port_fd1, "endpoints/1/data", 0).unwrap();
        assert_eq!(usb.write_handle(ctl1c, &in_req), Ok(in_req.len()));
        let usb_c = Arc::clone(&usb);
        let in_thread = std::thread::spawn(move || {
            let mut b = [0u8; 4];
            usb_c.read_handle(data1c, &mut b, 0)
        });
        in_started_rx.recv().unwrap();

        usb.close_handle(ctl1c);
        usb.close_handle(data1c);
        assert_eq!(
            usb.open_handle(port_fd2, "endpoints/1/ctl", 0),
            Err(Error::new(EBUSY))
        );
        assert_eq!(
            usb.open_handle(port_fd2, "endpoints/1/data", 0),
            Err(Error::new(EBUSY))
        );

        allow_stall_tx.send(()).unwrap();
        assert_eq!(in_thread.join().unwrap(), Err(Error::new(EBADF)));
        {
            let st = usb.state.lock().unwrap();
            assert!(!st.eps[&1].in_flight);
            assert!(!st.eps[&1].abandoned_in_flight);
            assert!(st.eps[&1].halted);
            assert_eq!(st.eps[&1].if_state, EpIfState::Init);
        }

        let ctl2b = usb.open_handle(port_fd2, "endpoints/1/ctl", 0).unwrap();
        let data2b = usb.open_handle(port_fd2, "endpoints/1/data", 0).unwrap();
        let n = usb.read_handle(ctl2b, &mut ctl_buf, 0).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_buf[..n]).unwrap(),
            XhciEndpCtlRes::Idle
        ));
        assert_eq!(usb.write_handle(ctl2b, &status_req), Ok(status_req.len()));
        let n = usb.read_handle(ctl2b, &mut ctl_buf, 0).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_buf[..n]).unwrap(),
            XhciEndpCtlRes::Status(EndpointStatus::Halted)
        ));
        assert_eq!(usb.write_handle(ctl2b, &in_req), Err(Error::new(syscall::EPIPE)));

        assert_eq!(usb.write_handle(ctl2b, &reset_req), Ok(reset_req.len()));
        assert_eq!(usb.write_handle(ctl2b, &in_req), Ok(in_req.len()));
        assert_eq!(usb.read_handle(data2b, &mut data_buf, 0), Ok(4));
        assert_eq!(&data_buf, b"c2ok");
        let n = usb.read_handle(ctl2b, &mut ctl_buf, 0).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_buf[..n]).unwrap(),
            XhciEndpCtlRes::TransferResult(PortTransferStatus {
                kind: PortTransferStatusKind::Success,
                bytes_transferred: 4,
            })
        ));
        usb.close_handle(ctl2b);
        usb.close_handle(data2b);

        // 5. Distinct caller PIDs opening through the same shared scheme_root dirfd also cannot
        // share a session; closing both handles retires the endpoint session cleanly.
        let pid100_ctl = usb
            .open_handle_for_caller(root_fd, "port1/endpoints/1/ctl", 0, 100)
            .unwrap();
        assert_eq!(
            usb.open_handle_for_caller(root_fd, "port1/endpoints/1/data", 0, 200),
            Err(Error::new(EBUSY))
        );
        assert_eq!(
            usb.open_handle_for_caller(root_fd, "port1/endpoints/1/ctl", 0, 200),
            Err(Error::new(EBUSY))
        );
        let pid100_data = usb
            .open_handle_for_caller(root_fd, "port1/endpoints/1/data", 0, 100)
            .unwrap();
        usb.close_handle(pid100_ctl);
        usb.close_handle(pid100_data);
        let fresh_ctl = usb.open_handle(port_fd1, "endpoints/1/ctl", 0).unwrap();
        usb.close_handle(fresh_ctl);

        backend.join().unwrap();
    }

    #[test]
    fn abandoned_interrupt_in_unlinks_retires_and_allows_clean_reopen() {
        let ep_intr_in = EndpDesc {
            kind: 5,
            address: 0x81,
            attributes: 0x03, // Interrupt
            max_packet_size: 8,
            interval: 1,
            ssc: None,
            sspc: None,
        };
        let dev = DevDesc {
            kind: 1,
            usb: 0x0200,
            class: 0,
            sub_class: 0,
            protocol: 0,
            packet_size: 64,
            vendor: 0x1234,
            product: 0x567D,
            release: 0x0100,
            manufacturer_str: None,
            product_str: None,
            serial_str: None,
            config_descs: smallvec::smallvec![ConfDesc {
                kind: 2,
                configuration_value: 1,
                configuration: None,
                attributes: 0x80,
                max_power: 50,
                interface_descs: smallvec::smallvec![IfDesc {
                    kind: 4,
                    number: 0,
                    alternate_setting: 0,
                    class: 3,
                    sub_class: 1,
                    protocol: 2,
                    interface_str: None,
                    endpoints: smallvec::smallvec![ep_intr_in],
                    unknown_descs: SmallVec::new(),
                }],
                unknown_descs: SmallVec::new(),
            }],
        };

        let (link_w, mut backend_r) = channel_pair();
        let (mut backend_w, link_r) = channel_pair();
        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        {
            let inf = Arc::clone(&in_flight);
            std::thread::spawn(move || {
                let _ = reader_loop(link_r, inf);
            });
        }
        let link = Arc::new(Link::new(link_w, 0x0008_0001, UsbSpeed::High, in_flight));
        let desc_json = serde_json::to_vec(&dev).unwrap();
        let usb = Arc::new(Usb::new("usb.qubes-unlink-test".into(), link, dev, desc_json));

        let (s1_tx, s1_rx) = std::sync::mpsc::channel::<()>();
        let (s2_tx, s2_rx) = std::sync::mpsc::channel::<()>();
        let (s3_tx, s3_rx) = std::sync::mpsc::channel::<()>();
        let (send_late_tx, send_late_rx) = std::sync::mpsc::channel::<()>();
        let (s4_tx, s4_rx) = std::sync::mpsc::channel::<()>();
        let (s5_tx, s5_rx) = std::sync::mpsc::channel::<()>();

        let backend = std::thread::spawn(move || {
            fn reply_submit<W: Write>(w: &mut W, seq: u32, status: i32, data: &[u8]) {
                let mut ret = Vec::with_capacity(48 + data.len());
                for word in [
                    RET_SUBMIT,
                    seq,
                    0,
                    0,
                    0,
                    status as u32,
                    data.len() as u32,
                    0,
                    0,
                    0,
                    0,
                    0,
                ] {
                    ret.extend_from_slice(&word.to_be_bytes());
                }
                ret.extend_from_slice(data);
                w.write_all(&ret).unwrap();
                w.flush().unwrap();
            }

            fn reply_unlink<W: Write>(w: &mut W, seq: u32, status: i32) {
                let mut ret = Vec::with_capacity(48);
                for word in [RET_UNLINK, seq, 0, 0, 0, status as u32, 0, 0, 0, 0, 0, 0] {
                    ret.extend_from_slice(&word.to_be_bytes());
                }
                w.write_all(&ret).unwrap();
                w.flush().unwrap();
            }

            fn read_frame<R: Read>(r: &mut R) -> (u32, u32, u8, u8, u32) {
                let mut hdr = [0u8; 48];
                r.read_exact(&mut hdr).unwrap();
                let cmd = u32::from_be_bytes(hdr[0..4].try_into().unwrap());
                let seq = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
                if cmd == CMD_UNLINK {
                    let target = u32::from_be_bytes(hdr[20..24].try_into().unwrap());
                    return (cmd, seq, 0, 0, target);
                }
                let dir = u32::from_be_bytes(hdr[12..16].try_into().unwrap());
                let ep = hdr[19];
                let len = u32::from_be_bytes(hdr[24..28].try_into().unwrap());
                let bm_req = hdr[40];
                let b_req = hdr[41];
                if dir == 0 && len > 0 {
                    let mut out_buf = vec![0u8; len as usize];
                    r.read_exact(&mut out_buf).unwrap();
                }
                (
                    cmd,
                    seq,
                    ep,
                    if bm_req == 0 && b_req == 9 { 9 } else { b_req },
                    len,
                )
            }

            // Config: SET_CONFIGURATION(1)
            let (cmd, seq1, ep, req, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep, req), (CMD_SUBMIT, 0, 9));
            reply_submit(&mut backend_w, seq1, 0, &[]);

            // 1. Abandoned IN -> CMD_UNLINK -> RET_UNLINK(ECONNRESET), no RET_SUBMIT -> clean reopen
            let (cmd, seq2, ep, _, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep), (CMD_SUBMIT, 1));
            s1_tx.send(()).unwrap();
            let (cmd, u_seq2, _, _, target2) = read_frame(&mut backend_r);
            assert_eq!((cmd, target2), (CMD_UNLINK, seq2));
            reply_unlink(&mut backend_w, u_seq2, ECONNRESET);

            let (cmd, seq3, ep, _, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep), (CMD_SUBMIT, 1));
            reply_submit(&mut backend_w, seq3, 0, b"fresh001");

            // 2. Abandoned IN -> CMD_UNLINK -> RET_UNLINK(0) alone (no RET_SUBMIT) -> wakes cleanly
            let (cmd, seq4, ep, _, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep), (CMD_SUBMIT, 1));
            s2_tx.send(()).unwrap();
            let (cmd, u_seq4, _, _, target4) = read_frame(&mut backend_r);
            assert_eq!((cmd, target4), (CMD_UNLINK, seq4));
            reply_unlink(&mut backend_w, u_seq4, 0);

            let (cmd, seq5, ep, _, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep), (CMD_SUBMIT, 1));
            reply_submit(&mut backend_w, seq5, 0, b"fresh002");

            // 3. Reordered RET_UNLINK(0) BEFORE late RET_SUBMIT(seq6, b"late0003") -> drained cleanly
            let (cmd, seq6, ep, _, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep), (CMD_SUBMIT, 1));
            s3_tx.send(()).unwrap();
            let (cmd, u_seq6, _, _, target6) = read_frame(&mut backend_r);
            assert_eq!((cmd, target6), (CMD_UNLINK, seq6));
            reply_unlink(&mut backend_w, u_seq6, 0);
            send_late_rx.recv().unwrap();
            reply_submit(&mut backend_w, seq6, 0, b"late0003");

            let (cmd, seq7, ep, _, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep), (CMD_SUBMIT, 1));
            reply_submit(&mut backend_w, seq7, 0, b"fresh003");

            // 4. Abandoned IN -> RET_UNLINK(EPIPE) (no RET_SUBMIT) -> halted preserved + Reset recovers
            let (cmd, seq8, ep, _, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep), (CMD_SUBMIT, 1));
            s4_tx.send(()).unwrap();
            let (cmd, u_seq8, _, _, target8) = read_frame(&mut backend_r);
            assert_eq!((cmd, target8), (CMD_UNLINK, seq8));
            reply_unlink(&mut backend_w, u_seq8, EPIPE);

            let (cmd, seq9, ep, req9, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep, req9), (CMD_SUBMIT, 0, 1));
            reply_submit(&mut backend_w, seq9, 0, &[]);

            // 5. Active cancel_urb -> ECANCELED + reuse without spurious pre-submit CMD_SUBMIT
            let (cmd, seq10, ep, _, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep), (CMD_SUBMIT, 1));
            s5_tx.send(()).unwrap();
            let (cmd, u_seq10, _, _, target10) = read_frame(&mut backend_r);
            assert_eq!((cmd, target10), (CMD_UNLINK, seq10));
            reply_unlink(&mut backend_w, u_seq10, ECONNRESET);

            let (cmd, seq11, ep, _, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep), (CMD_SUBMIT, 1));
            reply_submit(&mut backend_w, seq11, 0, b"reused05");
        });

        let root_fd = usb.scheme_root_handle().unwrap();
        let port_fd1 = usb.open_handle(root_fd, "port1", 0).unwrap();
        let port_fd2 = usb.open_handle(root_fd, "port1", 0).unwrap();
        usb.configure(&ConfigureEndpointsReq {
            config_desc: 1,
            interface_desc: None,
            alternate_setting: None,
            hub_ports: None,
        })
        .unwrap();

        let in_req_8 = serde_json::to_vec(&XhciEndpCtlReq::Transfer {
            direction: XhciEndpCtlDirection::In,
            count: 8,
        })
        .unwrap();
        let status_req = serde_json::to_vec(&XhciEndpCtlReq::Status).unwrap();
        let reset_req =
            serde_json::to_vec(&XhciEndpCtlReq::Reset { no_clear_feature: false }).unwrap();
        let mut ctl_buf = [0u8; 256];
        let mut data_buf = [0u8; 8];

        // 1. Abandoned interrupt IN, RET_UNLINK(ECONNRESET) without RET_SUBMIT
        let ctl1a = usb.open_handle(port_fd1, "endpoints/1/ctl", 0).unwrap();
        let data1a = usb.open_handle(port_fd1, "endpoints/1/data", 0).unwrap();
        assert_eq!(usb.write_handle(ctl1a, &in_req_8), Ok(in_req_8.len()));
        let usb_c1 = Arc::clone(&usb);
        let t1 = std::thread::spawn(move || {
            let mut b = [0u8; 8];
            usb_c1.read_handle(data1a, &mut b, 0)
        });
        s1_rx.recv().unwrap();
        usb.close_handle(ctl1a);
        usb.close_handle(data1a);
        assert_eq!(t1.join().unwrap(), Err(Error::new(EBADF)));
        {
            let st = usb.state.lock().unwrap();
            assert!(!st.eps[&1].in_flight);
            assert!(!st.eps[&1].abandoned_in_flight);
            assert!(!st.eps[&1].halted);
            assert_eq!(st.eps[&1].if_state, EpIfState::Init);
        }
        let ctl2a = usb.open_handle(port_fd2, "endpoints/1/ctl", 0).unwrap();
        let data2a = usb.open_handle(port_fd2, "endpoints/1/data", 0).unwrap();
        let n = usb.read_handle(ctl2a, &mut ctl_buf, 0).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_buf[..n]).unwrap(),
            XhciEndpCtlRes::Idle
        ));
        assert_eq!(usb.write_handle(ctl2a, &in_req_8), Ok(in_req_8.len()));
        assert_eq!(usb.read_handle(data2a, &mut data_buf, 0), Ok(8));
        assert_eq!(&data_buf, b"fresh001");
        let n = usb.read_handle(ctl2a, &mut ctl_buf, 0).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_buf[..n]).unwrap(),
            XhciEndpCtlRes::TransferResult(_)
        ));
        usb.close_handle(ctl2a);
        usb.close_handle(data2a);

        // 2. Abandoned interrupt IN, RET_UNLINK(0) without RET_SUBMIT wakes cleanly
        let ctl1b = usb.open_handle(port_fd1, "endpoints/1/ctl", 0).unwrap();
        let data1b = usb.open_handle(port_fd1, "endpoints/1/data", 0).unwrap();
        assert_eq!(usb.write_handle(ctl1b, &in_req_8), Ok(in_req_8.len()));
        let usb_c2 = Arc::clone(&usb);
        let t2 = std::thread::spawn(move || {
            let mut b = [0u8; 8];
            usb_c2.read_handle(data1b, &mut b, 0)
        });
        s2_rx.recv().unwrap();
        usb.close_handle(ctl1b);
        usb.close_handle(data1b);
        assert_eq!(t2.join().unwrap(), Err(Error::new(EBADF)));
        let ctl2b = usb.open_handle(port_fd2, "endpoints/1/ctl", 0).unwrap();
        let data2b = usb.open_handle(port_fd2, "endpoints/1/data", 0).unwrap();
        assert_eq!(usb.write_handle(ctl2b, &in_req_8), Ok(in_req_8.len()));
        assert_eq!(usb.read_handle(data2b, &mut data_buf, 0), Ok(8));
        assert_eq!(&data_buf, b"fresh002");
        let _ = usb.read_handle(ctl2b, &mut ctl_buf, 0).unwrap();
        usb.close_handle(ctl2b);
        usb.close_handle(data2b);

        // 3. Reordered RET_UNLINK(0) followed by late RET_SUBMIT(seq6, b"late0003") -> drained cleanly
        let ctl1c = usb.open_handle(port_fd1, "endpoints/1/ctl", 0).unwrap();
        let data1c = usb.open_handle(port_fd1, "endpoints/1/data", 0).unwrap();
        assert_eq!(usb.write_handle(ctl1c, &in_req_8), Ok(in_req_8.len()));
        let usb_c3 = Arc::clone(&usb);
        let t3 = std::thread::spawn(move || {
            let mut b = [0u8; 8];
            usb_c3.read_handle(data1c, &mut b, 0)
        });
        s3_rx.recv().unwrap();
        usb.close_handle(ctl1c);
        usb.close_handle(data1c);
        assert_eq!(t3.join().unwrap(), Err(Error::new(EBADF)));
        send_late_tx.send(()).unwrap();
        let ctl2c = usb.open_handle(port_fd2, "endpoints/1/ctl", 0).unwrap();
        let data2c = usb.open_handle(port_fd2, "endpoints/1/data", 0).unwrap();
        let n = usb.read_handle(ctl2c, &mut ctl_buf, 0).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_buf[..n]).unwrap(),
            XhciEndpCtlRes::Idle
        ));
        assert_eq!(usb.write_handle(ctl2c, &in_req_8), Ok(in_req_8.len()));
        assert_eq!(usb.read_handle(data2c, &mut data_buf, 0), Ok(8));
        assert_eq!(&data_buf, b"fresh003");
        let n = usb.read_handle(ctl2c, &mut ctl_buf, 0).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_buf[..n]).unwrap(),
            XhciEndpCtlRes::TransferResult(PortTransferStatus {
                kind: PortTransferStatusKind::Success,
                bytes_transferred: 8,
            })
        ));
        usb.close_handle(ctl2c);
        usb.close_handle(data2c);

        // 4. Abandoned IN -> RET_UNLINK(EPIPE) without RET_SUBMIT preserves halted=true; Reset recovers
        let ctl1d = usb.open_handle(port_fd1, "endpoints/1/ctl", 0).unwrap();
        let data1d = usb.open_handle(port_fd1, "endpoints/1/data", 0).unwrap();
        assert_eq!(usb.write_handle(ctl1d, &in_req_8), Ok(in_req_8.len()));
        let usb_c4 = Arc::clone(&usb);
        let t4 = std::thread::spawn(move || {
            let mut b = [0u8; 8];
            usb_c4.read_handle(data1d, &mut b, 0)
        });
        s4_rx.recv().unwrap();
        usb.close_handle(ctl1d);
        usb.close_handle(data1d);
        assert_eq!(t4.join().unwrap(), Err(Error::new(EBADF)));
        {
            let st = usb.state.lock().unwrap();
            assert!(!st.eps[&1].in_flight);
            assert!(!st.eps[&1].abandoned_in_flight);
            assert!(st.eps[&1].halted);
            assert_eq!(st.eps[&1].if_state, EpIfState::Init);
        }
        let ctl2d = usb.open_handle(port_fd2, "endpoints/1/ctl", 0).unwrap();
        let data2d = usb.open_handle(port_fd2, "endpoints/1/data", 0).unwrap();
        assert_eq!(usb.write_handle(ctl2d, &status_req), Ok(status_req.len()));
        let n = usb.read_handle(ctl2d, &mut ctl_buf, 0).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_buf[..n]).unwrap(),
            XhciEndpCtlRes::Status(EndpointStatus::Halted)
        ));
        assert_eq!(usb.write_handle(ctl2d, &reset_req), Ok(reset_req.len()));

        // 5. Active cancel_urb -> ECANCELED + Init + pre-submit cancel -> clean reuse
        assert_eq!(usb.write_handle(ctl2d, &in_req_8), Ok(in_req_8.len()));
        let cancel5 = Arc::new(UrbCancelHandle::new());
        let cancel5_c = Arc::clone(&cancel5);
        let usb_c5 = Arc::clone(&usb);
        let t5 = std::thread::spawn(move || {
            let mut b = [0u8; 8];
            usb_c5.read_handle_cancellable(data2d, &mut b, 0, &cancel5_c)
        });
        s5_rx.recv().unwrap();
        usb.link.cancel_urb(&cancel5);
        assert_eq!(t5.join().unwrap(), Err(Error::new(ECANCELED)));
        {
            let st = usb.state.lock().unwrap();
            assert!(!st.eps[&1].in_flight);
            assert!(!st.eps[&1].abandoned_in_flight);
            assert!(!st.eps[&1].halted);
            assert_eq!(st.eps[&1].if_state, EpIfState::Init);
            assert_eq!(st.eps[&1].ctl_owner, Some(ctl2d));
            assert_eq!(st.eps[&1].data_owner, Some(data2d));
        }
        let n = usb.read_handle(ctl2d, &mut ctl_buf, 0).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_buf[..n]).unwrap(),
            XhciEndpCtlRes::Idle
        ));

        // Pre-submit cancel writes zero CMD_SUBMIT frames and resets EpIfState::Init.
        assert_eq!(usb.write_handle(ctl2d, &in_req_8), Ok(in_req_8.len()));
        let cancel_pre = Arc::new(UrbCancelHandle::new());
        usb.link.cancel_urb(&cancel_pre);
        assert_eq!(
            usb.read_handle_cancellable(data2d, &mut data_buf, 0, &cancel_pre),
            Err(Error::new(ECANCELED))
        );
        {
            let st = usb.state.lock().unwrap();
            assert!(!st.eps[&1].in_flight);
            assert_eq!(st.eps[&1].if_state, EpIfState::Init);
        }

        // Subsequent transfer on the same handles succeeds directly as seq11.
        assert_eq!(usb.write_handle(ctl2d, &in_req_8), Ok(in_req_8.len()));
        assert_eq!(usb.read_handle(data2d, &mut data_buf, 0), Ok(8));
        assert_eq!(&data_buf, b"reused05");
        let _ = usb.read_handle(ctl2d, &mut ctl_buf, 0).unwrap();
        usb.close_handle(ctl2d);
        usb.close_handle(data2d);

        backend.join().unwrap();
    }

    #[test]
    fn cancel_registry_preserves_reused_request_id_registration() {
        let reg = ActiveCancelRegistry::<u32>::default();

        // Normal retire before write_response removes the handle cleanly.
        let h1 = reg.register(7);
        assert!(Arc::ptr_eq(&reg.lookup(7).unwrap(), &h1));
        assert!(reg.remove_if_same(7, &h1));
        assert!(reg.lookup(7).is_none());

        // If a second request reuses ID 7 before a stale handle's drop runs,
        // `remove_if_same` must preserve the newer registration.
        let h2 = reg.register(7);
        let stale_drop = reg.remove_if_same(7, &h1);
        assert!(!stale_drop);
        assert!(Arc::ptr_eq(&reg.lookup(7).unwrap(), &h2));

        // Only the matching handle removes the newer registration.
        assert!(reg.remove_if_same(7, &h2));
        assert!(reg.lookup(7).is_none());
    }

    #[test]
    fn reordered_unlink_zero_then_late_epipe_preserves_halt_and_respects_reset() {
        let ep_intr_in = EndpDesc {
            kind: 5,
            address: 0x81,
            attributes: 0x03, // Interrupt
            max_packet_size: 8,
            interval: 1,
            ssc: None,
            sspc: None,
        };
        let dev = DevDesc {
            kind: 1,
            usb: 0x0200,
            class: 0,
            sub_class: 0,
            protocol: 0,
            packet_size: 64,
            vendor: 0x1234,
            product: 0x567E,
            release: 0x0100,
            manufacturer_str: None,
            product_str: None,
            serial_str: None,
            config_descs: smallvec::smallvec![ConfDesc {
                kind: 2,
                configuration_value: 1,
                configuration: None,
                attributes: 0x80,
                max_power: 50,
                interface_descs: smallvec::smallvec![IfDesc {
                    kind: 4,
                    number: 0,
                    alternate_setting: 0,
                    class: 3,
                    sub_class: 1,
                    protocol: 2,
                    interface_str: None,
                    endpoints: smallvec::smallvec![ep_intr_in],
                    unknown_descs: SmallVec::new(),
                }],
                unknown_descs: SmallVec::new(),
            }],
        };

        let (link_w, mut backend_r) = channel_pair();
        let (mut backend_w, link_r) = channel_pair();
        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        {
            let inf = Arc::clone(&in_flight);
            std::thread::spawn(move || {
                let _ = reader_loop(link_r, inf);
            });
        }
        let link = Arc::new(Link::new(link_w, 0x0009_0001, UsbSpeed::High, in_flight));
        let desc_json = serde_json::to_vec(&dev).unwrap();
        let usb = Arc::new(Usb::new("usb.qubes-late-stall".into(), link, dev, desc_json));

        let (a_started_tx, a_started_rx) = std::sync::mpsc::channel::<()>();
        let (b_started_tx, b_started_rx) = std::sync::mpsc::channel::<()>();

        let backend = std::thread::spawn(move || {
            fn reply_submit<W: Write>(w: &mut W, seq: u32, status: i32, data: &[u8]) {
                let mut ret = Vec::with_capacity(48 + data.len());
                for word in [
                    RET_SUBMIT,
                    seq,
                    0,
                    0,
                    0,
                    status as u32,
                    data.len() as u32,
                    0,
                    0,
                    0,
                    0,
                    0,
                ] {
                    ret.extend_from_slice(&word.to_be_bytes());
                }
                ret.extend_from_slice(data);
                w.write_all(&ret).unwrap();
                w.flush().unwrap();
            }

            fn reply_unlink<W: Write>(w: &mut W, seq: u32, status: i32) {
                let mut ret = Vec::with_capacity(48);
                for word in [RET_UNLINK, seq, 0, 0, 0, status as u32, 0, 0, 0, 0, 0, 0] {
                    ret.extend_from_slice(&word.to_be_bytes());
                }
                w.write_all(&ret).unwrap();
                w.flush().unwrap();
            }

            fn read_frame<R: Read>(r: &mut R) -> (u32, u32, u8, u8, u32) {
                let mut hdr = [0u8; 48];
                r.read_exact(&mut hdr).unwrap();
                let cmd = u32::from_be_bytes(hdr[0..4].try_into().unwrap());
                let seq = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
                if cmd == CMD_UNLINK {
                    let target = u32::from_be_bytes(hdr[20..24].try_into().unwrap());
                    return (cmd, seq, 0, 0, target);
                }
                let dir = u32::from_be_bytes(hdr[12..16].try_into().unwrap());
                let ep = hdr[19];
                let len = u32::from_be_bytes(hdr[24..28].try_into().unwrap());
                let bm_req = hdr[40];
                let b_req = hdr[41];
                if dir == 0 && len > 0 {
                    let mut out_buf = vec![0u8; len as usize];
                    r.read_exact(&mut out_buf).unwrap();
                }
                (
                    cmd,
                    seq,
                    ep,
                    if bm_req == 0 && b_req == 9 { 9 } else { b_req },
                    len,
                )
            }

            // Config: SET_CONFIGURATION(1)
            let (cmd, seq1, ep, req, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep, req), (CMD_SUBMIT, 0, 9));
            reply_submit(&mut backend_w, seq1, 0, &[]);

            // Part A: RET_UNLINK(0) followed by late RET_SUBMIT(-EPIPE) preserves ep.halted=true.
            let (cmd, seq2, ep, _, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep), (CMD_SUBMIT, 1));
            a_started_tx.send(()).unwrap();
            let (cmd, u_seq2, _, _, target2) = read_frame(&mut backend_r);
            assert_eq!((cmd, target2), (CMD_UNLINK, seq2));
            reply_unlink(&mut backend_w, u_seq2, 0);

            // Wait for FIFO barrier GET_STATUS, then send late RET_SUBMIT(seq2, EPIPE) BEFORE
            // replying to the barrier so reader_loop processes seq2 deterministically first.
            let (cmd, seq_bar1, ep, req_bar1, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep, req_bar1), (CMD_SUBMIT, 0, 0));
            reply_submit(&mut backend_w, seq2, EPIPE, &[]);
            reply_submit(&mut backend_w, seq_bar1, 0, &[0, 0]);

            // Reset clears halt and advances reset_epoch.
            let (cmd, seq_rst1, ep, req_rst1, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep, req_rst1), (CMD_SUBMIT, 0, 1));
            reply_submit(&mut backend_w, seq_rst1, 0, &[]);

            // Part B: RET_UNLINK(0), then Reset (reset_epoch advances), THEN late RET_SUBMIT(-EPIPE)
            // -> stale stall must be ignored so endpoint remains Enabled.
            let (cmd, seq_ab2, ep, _, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep), (CMD_SUBMIT, 1));
            b_started_tx.send(()).unwrap();
            let (cmd, u_ab2, _, _, target_ab2) = read_frame(&mut backend_r);
            assert_eq!((cmd, target_ab2), (CMD_UNLINK, seq_ab2));
            reply_unlink(&mut backend_w, u_ab2, 0);

            let (cmd, seq_rst2, ep, req_rst2, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep, req_rst2), (CMD_SUBMIT, 0, 1));
            reply_submit(&mut backend_w, seq_rst2, 0, &[]);

            let (cmd, seq_bar2, ep, req_bar2, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep, req_bar2), (CMD_SUBMIT, 0, 0));
            reply_submit(&mut backend_w, seq_ab2, EPIPE, &[]);
            reply_submit(&mut backend_w, seq_bar2, 0, &[0, 0]);

            let (cmd, seq_ok, ep, _, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, ep), (CMD_SUBMIT, 1));
            reply_submit(&mut backend_w, seq_ok, 0, b"afterrst");
        });

        let root_fd = usb.scheme_root_handle().unwrap();
        let port_fd1 = usb.open_handle(root_fd, "port1", 0).unwrap();
        let port_fd2 = usb.open_handle(root_fd, "port1", 0).unwrap();
        usb.configure(&ConfigureEndpointsReq {
            config_desc: 1,
            interface_desc: None,
            alternate_setting: None,
            hub_ports: None,
        })
        .unwrap();

        let in_req_8 = serde_json::to_vec(&XhciEndpCtlReq::Transfer {
            direction: XhciEndpCtlDirection::In,
            count: 8,
        })
        .unwrap();
        let status_req = serde_json::to_vec(&XhciEndpCtlReq::Status).unwrap();
        let reset_req =
            serde_json::to_vec(&XhciEndpCtlReq::Reset { no_clear_feature: false }).unwrap();
        let mut ctl_buf = [0u8; 256];
        let mut data_buf = [0u8; 8];

        // Part A: Abandon ep 1, wake on RET_UNLINK(0), then receive late RET_SUBMIT(-EPIPE).
        let ctl1 = usb.open_handle(port_fd1, "endpoints/1/ctl", 0).unwrap();
        let data1 = usb.open_handle(port_fd1, "endpoints/1/data", 0).unwrap();
        assert_eq!(usb.write_handle(ctl1, &in_req_8), Ok(in_req_8.len()));
        let usb_a = Arc::clone(&usb);
        let t_a = std::thread::spawn(move || {
            let mut b = [0u8; 8];
            usb_a.read_handle(data1, &mut b, 0)
        });
        a_started_rx.recv().unwrap();
        usb.close_handle(ctl1);
        usb.close_handle(data1);
        assert_eq!(t_a.join().unwrap(), Err(Error::new(EBADF)));

        // Barrier ensures reader_loop has processed late RET_SUBMIT(seq2, EPIPE).
        let _ = usb.link.control(0x80, 0x00, 0, 0, &[], 2).unwrap();

        let ctl2 = usb.open_handle(port_fd2, "endpoints/1/ctl", 0).unwrap();
        let data2 = usb.open_handle(port_fd2, "endpoints/1/data", 0).unwrap();
        assert_eq!(usb.write_handle(ctl2, &status_req), Ok(status_req.len()));
        let n = usb.read_handle(ctl2, &mut ctl_buf, 0).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_buf[..n]).unwrap(),
            XhciEndpCtlRes::Status(EndpointStatus::Halted)
        ));
        assert_eq!(usb.write_handle(ctl2, &in_req_8), Err(Error::new(syscall::EPIPE)));
        assert_eq!(usb.write_handle(ctl2, &reset_req), Ok(reset_req.len()));
        usb.close_handle(ctl2);
        usb.close_handle(data2);

        // Part B: Abandon ep 1 with RET_UNLINK(0), run Reset FIRST, THEN deliver late EPIPE.
        let ctl2b = usb.open_handle(port_fd1, "endpoints/1/ctl", 0).unwrap();
        let data2b = usb.open_handle(port_fd1, "endpoints/1/data", 0).unwrap();
        assert_eq!(usb.write_handle(ctl2b, &in_req_8), Ok(in_req_8.len()));
        let usb_b = Arc::clone(&usb);
        let t_b = std::thread::spawn(move || {
            let mut b = [0u8; 8];
            usb_b.read_handle(data2b, &mut b, 0)
        });
        b_started_rx.recv().unwrap();
        usb.close_handle(ctl2b);
        usb.close_handle(data2b);
        assert_eq!(t_b.join().unwrap(), Err(Error::new(EBADF)));

        let ctl3 = usb.open_handle(port_fd2, "endpoints/1/ctl", 0).unwrap();
        let data3 = usb.open_handle(port_fd2, "endpoints/1/data", 0).unwrap();
        assert_eq!(usb.write_handle(ctl3, &reset_req), Ok(reset_req.len()));

        // Barrier guarantees reader_loop processed post-reset late RET_SUBMIT(seq_ab2, EPIPE).
        let _ = usb.link.control(0x80, 0x00, 0, 0, &[], 2).unwrap();

        assert_eq!(usb.write_handle(ctl3, &status_req), Ok(status_req.len()));
        let n = usb.read_handle(ctl3, &mut ctl_buf, 0).unwrap();
        assert!(matches!(
            serde_json::from_slice::<XhciEndpCtlRes>(&ctl_buf[..n]).unwrap(),
            XhciEndpCtlRes::Status(EndpointStatus::Enabled)
        ));
        assert_eq!(usb.write_handle(ctl3, &in_req_8), Ok(in_req_8.len()));
        assert_eq!(usb.read_handle(data3, &mut data_buf, 0), Ok(8));
        assert_eq!(&data_buf, b"afterrst");
        let _ = usb.read_handle(ctl3, &mut ctl_buf, 0).unwrap();
        usb.close_handle(ctl3);
        usb.close_handle(data3);

        backend.join().unwrap();
    }

    #[test]
    fn configure_requests_honor_scheme_cancellation_and_release_gate() {
        let ep_bulk_in = EndpDesc {
            kind: 5,
            address: 0x81,
            attributes: 0x02,
            max_packet_size: 512,
            interval: 0,
            ssc: None,
            sspc: None,
        };
        let dev = DevDesc {
            kind: 1,
            usb: 0x0200,
            class: 0,
            sub_class: 0,
            protocol: 0,
            packet_size: 64,
            vendor: 0x1234,
            product: 0x567F,
            release: 0x0100,
            manufacturer_str: None,
            product_str: None,
            serial_str: None,
            config_descs: smallvec::smallvec![ConfDesc {
                kind: 2,
                configuration_value: 1,
                configuration: None,
                attributes: 0x80,
                max_power: 50,
                interface_descs: smallvec::smallvec![
                    IfDesc {
                        kind: 4,
                        number: 0,
                        alternate_setting: 0,
                        class: 8,
                        sub_class: 6,
                        protocol: 0x50,
                        interface_str: None,
                        endpoints: smallvec::smallvec![ep_bulk_in],
                        unknown_descs: SmallVec::new(),
                    },
                    IfDesc {
                        kind: 4,
                        number: 0,
                        alternate_setting: 1,
                        class: 8,
                        sub_class: 6,
                        protocol: 0x50,
                        interface_str: None,
                        endpoints: smallvec::smallvec![ep_bulk_in],
                        unknown_descs: SmallVec::new(),
                    },
                ],
                unknown_descs: SmallVec::new(),
            }],
        };

        let (link_w, mut backend_r) = channel_pair();
        let (mut backend_w, link_r) = channel_pair();
        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        {
            let inf = Arc::clone(&in_flight);
            std::thread::spawn(move || {
                let _ = reader_loop(link_r, inf);
            });
        }
        let link = Arc::new(Link::new(link_w, 0x000A_0001, UsbSpeed::High, in_flight));
        let desc_json = serde_json::to_vec(&dev).unwrap();
        let usb = Arc::new(Usb::new("usb.qubes-cfg-cancel".into(), link, dev, desc_json));

        let (cfg_started_tx, cfg_started_rx) = std::sync::mpsc::channel::<()>();
        let (if_started_tx, if_started_rx) = std::sync::mpsc::channel::<()>();

        let backend = std::thread::spawn(move || {
            fn reply_submit<W: Write>(w: &mut W, seq: u32, status: i32) {
                let mut ret = Vec::with_capacity(48);
                for word in [RET_SUBMIT, seq, 0, 0, 0, status as u32, 0, 0, 0, 0, 0, 0] {
                    ret.extend_from_slice(&word.to_be_bytes());
                }
                w.write_all(&ret).unwrap();
                w.flush().unwrap();
            }

            fn reply_unlink<W: Write>(w: &mut W, seq: u32, status: i32) {
                let mut ret = Vec::with_capacity(48);
                for word in [RET_UNLINK, seq, 0, 0, 0, status as u32, 0, 0, 0, 0, 0, 0] {
                    ret.extend_from_slice(&word.to_be_bytes());
                }
                w.write_all(&ret).unwrap();
                w.flush().unwrap();
            }

            fn read_frame<R: Read>(r: &mut R) -> (u32, u32, u8, u32) {
                let mut hdr = [0u8; 48];
                r.read_exact(&mut hdr).unwrap();
                let cmd = u32::from_be_bytes(hdr[0..4].try_into().unwrap());
                let seq = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
                if cmd == CMD_UNLINK {
                    let target = u32::from_be_bytes(hdr[20..24].try_into().unwrap());
                    return (cmd, seq, 0, target);
                }
                (cmd, seq, hdr[41], 0)
            }

            // Part A: Stalled SET_CONFIGURATION -> CMD_UNLINK -> RET_UNLINK(ECONNRESET)
            let (cmd, seq1, req1, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, req1), (CMD_SUBMIT, 9));
            cfg_started_tx.send(()).unwrap();
            let (cmd, u1, _, target1) = read_frame(&mut backend_r);
            assert_eq!((cmd, target1), (CMD_UNLINK, seq1));
            reply_unlink(&mut backend_w, u1, ECONNRESET);

            // Part B: Worker 1 succeeds SET_CONFIGURATION(1), stalls in SET_INTERFACE(0, 1);
            // Worker 2 wakes on ConfigureGate without touching the wire; then Worker 1 unlinks.
            let (cmd, seq2, req2, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, req2), (CMD_SUBMIT, 9));
            reply_submit(&mut backend_w, seq2, 0);

            let (cmd, seq3, req3, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, req3), (CMD_SUBMIT, 11));
            if_started_tx.send(()).unwrap();
            let (cmd, u3, _, target3) = read_frame(&mut backend_r);
            assert_eq!((cmd, target3), (CMD_UNLINK, seq3));
            reply_unlink(&mut backend_w, u3, ECONNRESET);

            // Part C: Subsequent uncancelled configure(1, 0, 1) completes cleanly.
            let (cmd, seq4, req4, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, req4), (CMD_SUBMIT, 9));
            reply_submit(&mut backend_w, seq4, 0);
            let (cmd, seq5, req5, _) = read_frame(&mut backend_r);
            assert_eq!((cmd, req5), (CMD_SUBMIT, 11));
            reply_submit(&mut backend_w, seq5, 0);
        });

        let root_fd = usb.scheme_root_handle().unwrap();
        let port_fd = usb.open_handle(root_fd, "port1", 0).unwrap();
        let cfg_req = ConfigureEndpointsReq {
            config_desc: 1,
            interface_desc: Some(0),
            alternate_setting: Some(1),
            hub_ports: None,
        };
        let cfg_json = serde_json::to_vec(&cfg_req).unwrap();

        // Part A: Cancel blocked SET_CONFIGURATION via write_handle_cancellable.
        let cfg_fd_a = usb.open_handle(port_fd, "configure", 0).unwrap();
        let cancel_a = Arc::new(UrbCancelHandle::new());
        let cancel_a_w = Arc::clone(&cancel_a);
        let usb_a = Arc::clone(&usb);
        let cfg_json_a = cfg_json.clone();
        let t_a = std::thread::spawn(move || {
            usb_a.write_handle_cancellable(cfg_fd_a, &cfg_json_a, &cancel_a_w)
        });
        cfg_started_rx.recv().unwrap();
        usb.link.cancel_urb(&cancel_a);
        assert_eq!(t_a.join().unwrap(), Err(Error::new(ECANCELED)));
        assert_eq!(usb.state.lock().unwrap().configured_cfg, None);
        usb.close_handle(cfg_fd_a);

        // Part B: Worker 1 blocks in SET_INTERFACE; Worker 2 blocks on ConfigureGate and cancels first.
        let cfg_fd1 = usb.open_handle(port_fd, "configure", 0).unwrap();
        let cfg_fd2 = usb.open_handle(port_fd, "configure", 0).unwrap();
        let cancel_w1 = Arc::new(UrbCancelHandle::new());
        let cancel_w1_t = Arc::clone(&cancel_w1);
        let usb_w1 = Arc::clone(&usb);
        let cfg_json_w1 = cfg_json.clone();
        let t_w1 = std::thread::spawn(move || {
            usb_w1.write_handle_cancellable(cfg_fd1, &cfg_json_w1, &cancel_w1_t)
        });
        if_started_rx.recv().unwrap();

        let cancel_w2 = Arc::new(UrbCancelHandle::new());
        let cancel_w2_t = Arc::clone(&cancel_w2);
        let usb_w2 = Arc::clone(&usb);
        let cfg_json_w2 = cfg_json.clone();
        let t_w2 = std::thread::spawn(move || {
            usb_w2.write_handle_cancellable(cfg_fd2, &cfg_json_w2, &cancel_w2_t)
        });
        while cancel_w2.state.lock().unwrap().on_cancel.is_none() {
            std::thread::yield_now();
        }
        usb.link.cancel_urb(&cancel_w2);
        assert_eq!(t_w2.join().unwrap(), Err(Error::new(ECANCELED)));

        usb.link.cancel_urb(&cancel_w1);
        assert_eq!(t_w1.join().unwrap(), Err(Error::new(ECANCELED)));
        assert_eq!(usb.state.lock().unwrap().configured_cfg, None);
        usb.close_handle(cfg_fd1);
        usb.close_handle(cfg_fd2);

        // Part C: Clean configure after cancellations succeeds and commits config_epoch=1.
        let cfg_fd3 = usb.open_handle(port_fd, "configure", 0).unwrap();
        assert_eq!(usb.write_handle(cfg_fd3, &cfg_json), Ok(cfg_json.len()));
        {
            let st = usb.state.lock().unwrap();
            assert_eq!(st.configured_cfg, Some(1));
            assert_eq!(st.configured_alts, vec![(0, 1)]);
            assert_eq!(st.config_epoch, 1);
        }
        usb.close_handle(cfg_fd3);

        backend.join().unwrap();
    }

    #[test]
    fn unacknowledged_unlink_exhaustion_terminates_link_safely() {
        let (link_w, mut backend_r) = channel_pair();
        let (mut backend_w, link_r) = channel_pair();
        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        let dead_reason = Arc::new(Mutex::new(None::<String>));
        {
            let inf = Arc::clone(&in_flight);
            std::thread::spawn(move || {
                let _ = reader_loop(link_r, inf);
            });
        }
        let link = Arc::new(Link::new(link_w, 0x000B_0001, UsbSpeed::High, Arc::clone(&in_flight)));
        {
            let dr = Arc::clone(&dead_reason);
            link.arm_detach_on_failure(Arc::new(move |why| {
                *dr.lock().unwrap() = Some(why.to_string());
            }));
        }

        let (sub_tx, sub_rx) = std::sync::mpsc::channel::<()>();
        let (release_backend_tx, release_backend_rx) = std::sync::mpsc::channel::<()>();
        let backend = std::thread::spawn(move || {
            fn read_frame<R: Read>(r: &mut R) -> (u32, u32, u32) {
                let mut hdr = [0u8; 48];
                r.read_exact(&mut hdr).unwrap();
                let cmd = u32::from_be_bytes(hdr[0..4].try_into().unwrap());
                let seq = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
                let target = if cmd == CMD_UNLINK {
                    u32::from_be_bytes(hdr[20..24].try_into().unwrap())
                } else {
                    0
                };
                (cmd, seq, target)
            }

            fn reply_submit<W: Write>(w: &mut W, seq: u32, data: &[u8]) {
                let mut ret = Vec::with_capacity(48 + data.len());
                for word in [
                    RET_SUBMIT,
                    seq,
                    0,
                    0,
                    0,
                    0,
                    data.len() as u32,
                    0,
                    0,
                    0,
                    0,
                    0,
                ] {
                    ret.extend_from_slice(&word.to_be_bytes());
                }
                ret.extend_from_slice(data);
                w.write_all(&ret).unwrap();
                w.flush().unwrap();
            }

            // Consume MAX_PENDING_UNLINKS pairs of (CMD_SUBMIT, CMD_UNLINK), returning only
            // RET_SUBMIT while withholding every RET_UNLINK.
            for _ in 0..MAX_PENDING_UNLINKS {
                let (cmd, seq, _) = read_frame(&mut backend_r);
                assert_eq!(cmd, CMD_SUBMIT);
                sub_tx.send(()).unwrap();
                let (ucmd, _, target) = read_frame(&mut backend_r);
                assert_eq!((ucmd, target), (CMD_UNLINK, seq));
                reply_submit(&mut backend_w, seq, b"12345678");
            }

            // 257th URB reaches wire; cancel hits exhaustion BEFORE writing another CMD_UNLINK.
            // Hold backend open until main verifies the exhaustion error and empty state maps.
            let (cmd257, _, _) = read_frame(&mut backend_r);
            assert_eq!(cmd257, CMD_SUBMIT);
            sub_tx.send(()).unwrap();
            let _ = release_backend_rx.recv();
        });

        for _ in 0..MAX_PENDING_UNLINKS {
            let link_c = Arc::clone(&link);
            let cancel = Arc::new(UrbCancelHandle::new());
            let cancel_c = Arc::clone(&cancel);
            let t = std::thread::spawn(move || {
                link_c.submit_cancellable(0x81, true, [0; 8], &[], 8, 1, Some(&cancel_c), None)
            });
            sub_rx.recv().unwrap();
            link.cancel_urb(&cancel);
            let urb = t.join().unwrap().unwrap();
            assert_eq!(urb.data, b"12345678");
        }
        assert_eq!(
            in_flight.lock().unwrap().pending_unlinks.len(),
            MAX_PENDING_UNLINKS
        );

        let cancel257 = Arc::new(UrbCancelHandle::new());
        let cancel257_c = Arc::clone(&cancel257);
        let link257 = Arc::clone(&link);
        let t257 = std::thread::spawn(move || {
            link257.submit_cancellable(0x81, true, [0; 8], &[], 8, 1, Some(&cancel257_c), None)
        });
        sub_rx.recv().unwrap();
        link.cancel_urb(&cancel257);

        assert!(matches!(t257.join().unwrap(), Err(SubmitError::Io(_))));
        let why = dead_reason
            .lock()
            .unwrap()
            .clone()
            .expect("on_dead must fire when pending_unlinks saturates");
        assert!(why.contains("unacknowledged"), "unexpected reason: {why}");
        {
            let inf = in_flight.lock().unwrap();
            assert!(inf.pending_unlinks.is_empty());
            assert!(inf.pending.is_empty());
        }
        assert!(matches!(
            link.submit_cancellable(0x81, true, [0; 8], &[], 8, 1, None, None),
            Err(SubmitError::Io(_))
        ));

        release_backend_tx.send(()).unwrap();
        drop(link);
        backend.join().unwrap();
    }

    #[test]
    fn delayed_unlink_ack_cannot_cancel_newer_submission_after_seq_wraparound() {
        // Part A: Sequence allocation skips outstanding unlink target_seq values across u32 wraparound.
        let (link_w, mut backend_r) = channel_pair();
        let (mut backend_w, link_r) = channel_pair();
        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        {
            let mut inf = in_flight.lock().unwrap();
            inf.next_submit_id = 1;
            inf.pending_unlinks.insert(
                50,
                PendingUnlink {
                    target_seq: 1,
                    target_submit_id: 1,
                },
            );
        }
        {
            let inf = Arc::clone(&in_flight);
            std::thread::spawn(move || {
                let _ = reader_loop(link_r, inf);
            });
        }
        let link = Link::new(link_w, 0x000C_0001, UsbSpeed::High, Arc::clone(&in_flight));
        link.writer.lock().unwrap().next_seq = u32::MAX;

        let backend = std::thread::spawn(move || {
            let mut hdr = [0u8; 48];
            backend_r.read_exact(&mut hdr).unwrap();
            let cmd = u32::from_be_bytes(hdr[0..4].try_into().unwrap());
            let seq = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
            assert_eq!(cmd, CMD_SUBMIT);
            assert_eq!(seq, 2, "must skip reserved unlink target_seq 1 after wrap");

            let mut unlink_ret = Vec::with_capacity(48);
            for w in [RET_UNLINK, 50, 0, 0, 0, ECONNRESET as u32, 0, 0, 0, 0, 0, 0] {
                unlink_ret.extend_from_slice(&w.to_be_bytes());
            }
            backend_w.write_all(&unlink_ret).unwrap();

            let mut submit_ret = Vec::with_capacity(56);
            for w in [RET_SUBMIT, seq, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0] {
                submit_ret.extend_from_slice(&w.to_be_bytes());
            }
            submit_ret.extend_from_slice(b"wrapped2");
            backend_w.write_all(&submit_ret).unwrap();
            backend_w.flush().unwrap();
        });

        let urb = link
            .submit_cancellable(0x81, true, [0; 8], &[], 8, 1, None, None)
            .unwrap();
        assert_eq!(urb.data, b"wrapped2");
        assert!(in_flight.lock().unwrap().pending_unlinks.is_empty());
        drop(link);
        backend.join().unwrap();

        // Part B: Direct RET_UNLINK identity verification ignores stale target_submit_id collisions.
        let inf_id = Arc::new(Mutex::new(InFlightUrbs::default()));
        let (tx_new, rx_new) = channel();
        {
            let mut inf = inf_id.lock().unwrap();
            inf.pending.insert(
                1,
                PendingUrb {
                    submit_id: 2,
                    dir_in: true,
                    req_len: 8,
                    late_stall: None,
                    tx: tx_new,
                },
            );
            inf.pending_unlinks.insert(
                50,
                PendingUnlink {
                    target_seq: 1,
                    target_submit_id: 1,
                },
            );
        }
        let mut stale_unlink = Vec::with_capacity(48);
        for w in [RET_UNLINK, 50, 0, 0, 0, ECONNRESET as u32, 0, 0, 0, 0, 0, 0] {
            stale_unlink.extend_from_slice(&w.to_be_bytes());
        }
        let mut cur = std::io::Cursor::new(stale_unlink);
        assert!(matches!(
            read_usbip_reply(&mut cur, &inf_id),
            Ok(ReadReplyOutcome::UnlinkHandled)
        ));
        assert!(rx_new.try_recv().is_err());
        {
            let inf = inf_id.lock().unwrap();
            assert_eq!(inf.pending.get(&1).map(|p| p.submit_id), Some(2));
            assert!(inf.pending_unlinks.is_empty());
            assert!(inf.unlinked_late.is_empty());
        }
    }

    #[test]
    fn request_pool_rejects_excess_work_when_all_workers_are_busy() {
        let pool = RequestPool::with_max_workers(
            2,
            Arc::new(|run| std::thread::Builder::new().spawn(run).map(|_| ())),
        );
        let (s1_tx, s1_rx) = channel();
        let (s2_tx, s2_rx) = channel();
        let (u1_tx, u1_rx) = channel();
        let (u2_tx, u2_rx) = channel();
        let (d1_tx, d1_rx) = channel();
        let (d2_tx, d2_rx) = channel();

        pool.try_dispatch(1u32, move |v| {
            s1_tx.send(v).unwrap();
            u1_rx.recv().unwrap();
            d1_tx.send(v).unwrap();
        })
        .unwrap();
        pool.try_dispatch(2u32, move |v| {
            s2_tx.send(v).unwrap();
            u2_rx.recv().unwrap();
            d2_tx.send(v).unwrap();
        })
        .unwrap();

        assert_eq!(s1_rx.recv().unwrap(), 1);
        assert_eq!(s2_rx.recv().unwrap(), 2);

        // Both workers are occupied (e.g. blocked SET_CONFIGURATION + gate waiter); excess call
        // must fail immediately with Err(item) (EAGAIN) without queueing unanswered work.
        let excess = pool.try_dispatch(99u32, |_| unreachable!("excess work must not enqueue"));
        assert_eq!(excess, Err(99u32));
        {
            let st = pool.shared.0.lock().unwrap();
            assert_eq!(st.total_workers, 2);
            assert!(st.queue.is_empty());
        }

        // Unblock one worker, wait until it becomes idle, and verify a new dispatch runs.
        u1_tx.send(()).unwrap();
        assert_eq!(d1_rx.recv().unwrap(), 1);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if pool.shared.0.lock().unwrap().idle_workers >= 1 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for finished worker to become idle"
            );
            std::thread::yield_now();
        }
        let (d3_tx, d3_rx) = channel();
        pool.try_dispatch(42u32, move |v| {
            d3_tx.send(v).unwrap();
        })
        .unwrap();
        assert_eq!(d3_rx.recv().unwrap(), 42);

        u2_tx.send(()).unwrap();
        assert_eq!(d2_rx.recv().unwrap(), 2);
    }

    #[test]
    fn paused_cancel_cannot_unlink_reused_seq_after_wraparound() {
        let (link_w, mut backend_r) = channel_pair();
        let (mut backend_w, link_r) = channel_pair();
        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        let reader_handle = {
            let inf = Arc::clone(&in_flight);
            std::thread::spawn(move || reader_loop(link_r, inf))
        };
        let link = Arc::new(Link::new(link_w, 0x000D_0001, UsbSpeed::High, Arc::clone(&in_flight)));

        let (sub1_tx, sub1_rx) = channel();
        let (reply1_tx, reply1_rx) = channel();
        let (sub2_tx, sub2_rx) = channel();
        let (reply2_tx, reply2_rx) = channel();

        let backend = std::thread::spawn(move || {
            fn read_submit<R: Read>(r: &mut R) -> u32 {
                let mut hdr = [0u8; 48];
                r.read_exact(&mut hdr).unwrap();
                let cmd = u32::from_be_bytes(hdr[0..4].try_into().unwrap());
                let seq = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
                assert_eq!(cmd, CMD_SUBMIT);
                seq
            }

            fn write_submit_reply<W: Write>(w: &mut W, seq: u32, payload: &[u8]) {
                let mut ret = Vec::with_capacity(48 + payload.len());
                for word in [
                    RET_SUBMIT,
                    seq,
                    0,
                    0,
                    0,
                    0,
                    payload.len() as u32,
                    0,
                    0,
                    0,
                    0,
                    0,
                ] {
                    ret.extend_from_slice(&word.to_be_bytes());
                }
                ret.extend_from_slice(payload);
                w.write_all(&ret).unwrap();
                w.flush().unwrap();
            }

            let seq1 = read_submit(&mut backend_r);
            assert_eq!(seq1, 1);
            sub1_tx.send(()).unwrap();
            reply1_rx.recv().unwrap();
            write_submit_reply(&mut backend_w, seq1, b"first111");

            let seq2 = read_submit(&mut backend_r);
            assert_eq!(seq2, 1, "expected seq wraparound to reuse seq 1");
            sub2_tx.send(()).unwrap();
            reply2_rx.recv().unwrap();
            write_submit_reply(&mut backend_w, seq2, b"second22");

            let mut extra = [0u8; 1];
            assert_eq!(
                backend_r.read(&mut extra).unwrap(),
                0,
                "stale paused cancellation must not emit CMD_UNLINK onto wire"
            );
        });

        let cancel1 = Arc::new(UrbCancelHandle::new());
        let cancel1_t = Arc::clone(&cancel1);
        let link1 = Arc::clone(&link);
        let t1 = std::thread::spawn(move || {
            link1.submit_cancellable(0x81, true, [0; 8], &[], 8, 1, Some(&cancel1_t), None)
        });

        sub1_rx.recv().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if cancel1.state.lock().unwrap().target == Some((1, 1)) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for URB 1 cancel target"
            );
            std::thread::yield_now();
        }
        // Pause cancellation immediately after target capture, before acquiring writer lock.
        let (captured, _) = cancel1.begin_cancel();
        assert_eq!(captured, Some((1, 1)));

        reply1_tx.send(()).unwrap();
        let urb1 = t1.join().unwrap().unwrap();
        assert_eq!(urb1.data, b"first111");
        assert_eq!(cancel1.state.lock().unwrap().target, None);

        link.writer.lock().unwrap().next_seq = u32::MAX;
        let link2 = Arc::clone(&link);
        let t2 = std::thread::spawn(move || {
            link2.submit_cancellable(0x81, true, [0; 8], &[], 8, 1, None, None)
        });
        sub2_rx.recv().unwrap();
        assert_eq!(
            in_flight.lock().unwrap().pending.get(&1).map(|p| p.submit_id),
            Some(2)
        );

        // Resume paused cancel(1, 1) while (1, 2) is in flight.
        link.send_unlink_for_target(1, 1);
        {
            let inf = in_flight.lock().unwrap();
            assert!(inf.pending_unlinks.is_empty());
            assert_eq!(inf.pending.get(&1).map(|p| p.submit_id), Some(2));
            assert!(inf.dead_reason.is_none());
        }

        reply2_tx.send(()).unwrap();
        let urb2 = t2.join().unwrap().unwrap();
        assert_eq!(urb2.data, b"second22");
        assert!(in_flight.lock().unwrap().dead_reason.is_none());

        drop(link);
        backend.join().unwrap();
        let _ = reader_handle.join().unwrap();
    }

    #[test]
    fn unlinked_late_saturation_preserves_wraparound_reservations_and_terminates_safely() {
        let (link_w, mut backend_r) = channel_pair();
        let (mut backend_w, link_r) = channel_pair();
        let in_flight = Arc::new(Mutex::new(InFlightUrbs::default()));
        let dead_reason = Arc::new(Mutex::new(None::<String>));
        let reader_handle = {
            let inf = Arc::clone(&in_flight);
            std::thread::spawn(move || reader_loop(link_r, inf))
        };
        let link = Arc::new(Link::new(link_w, 0x000E_0001, UsbSpeed::High, Arc::clone(&in_flight)));
        {
            let dr = Arc::clone(&dead_reason);
            link.arm_detach_on_failure(Arc::new(move |why| {
                *dr.lock().unwrap() = Some(why.to_string());
            }));
        }

        let (sub_tx, sub_rx) = channel();
        let (release_backend_tx, release_backend_rx) = channel();
        let backend = std::thread::spawn(move || {
            fn read_frame<R: Read>(r: &mut R) -> (u32, u32, u32) {
                let mut hdr = [0u8; 48];
                r.read_exact(&mut hdr).unwrap();
                let cmd = u32::from_be_bytes(hdr[0..4].try_into().unwrap());
                let seq = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
                let target = if cmd == CMD_UNLINK {
                    u32::from_be_bytes(hdr[20..24].try_into().unwrap())
                } else {
                    0
                };
                (cmd, seq, target)
            }

            fn write_unlink_reply<W: Write>(w: &mut W, unlink_seq: u32, status: i32) {
                let mut ret = Vec::with_capacity(48);
                for word in [RET_UNLINK, unlink_seq, 0, 0, 0, status as u32, 0, 0, 0, 0, 0, 0] {
                    ret.extend_from_slice(&word.to_be_bytes());
                }
                w.write_all(&ret).unwrap();
                w.flush().unwrap();
            }

            fn write_submit_reply<W: Write>(w: &mut W, seq: u32, payload: &[u8]) {
                let mut ret = Vec::with_capacity(48 + payload.len());
                for word in [
                    RET_SUBMIT,
                    seq,
                    0,
                    0,
                    0,
                    0,
                    payload.len() as u32,
                    0,
                    0,
                    0,
                    0,
                    0,
                ] {
                    ret.extend_from_slice(&word.to_be_bytes());
                }
                ret.extend_from_slice(payload);
                w.write_all(&ret).unwrap();
                w.flush().unwrap();
            }

            // Phase 1: Fill unlinked_late to MAX_UNLINKED_LATE via RET_UNLINK(status=0) with no RET_SUBMIT.
            for i in 0..MAX_UNLINKED_LATE {
                let (cmd, seq, _) = read_frame(&mut backend_r);
                assert_eq!(cmd, CMD_SUBMIT);
                if i == 0 {
                    assert_eq!(seq, 1);
                }
                sub_tx.send(()).unwrap();
                let (ucmd, useq, target) = read_frame(&mut backend_r);
                assert_eq!((ucmd, target), (CMD_UNLINK, seq));
                write_unlink_reply(&mut backend_w, useq, 0);
            }

            // Phase 2: Wraparound while unlinked_late is saturated must skip reserved seq 1.
            let (cmd_w, seq_w, _) = read_frame(&mut backend_r);
            assert_eq!(cmd_w, CMD_SUBMIT);
            assert_eq!(seq_w, 2, "must skip reserved unlinked_late seq 1 after wrap");
            write_submit_reply(&mut backend_w, seq_w, b"wrapped!");

            // Phase 3: 257th unresolved zero-status unlink terminates link rather than evicting seq 1.
            let (cmd257, seq257, _) = read_frame(&mut backend_r);
            assert_eq!(cmd257, CMD_SUBMIT);
            assert_eq!(seq257, 2);
            sub_tx.send(()).unwrap();
            let (ucmd257, useq257, target257) = read_frame(&mut backend_r);
            assert_eq!((ucmd257, useq257, target257), (CMD_UNLINK, 4, 2));
            write_unlink_reply(&mut backend_w, useq257, 0);

            let _ = release_backend_rx.recv();
        });

        for _ in 0..MAX_UNLINKED_LATE {
            let link_c = Arc::clone(&link);
            let cancel = Arc::new(UrbCancelHandle::new());
            let cancel_c = Arc::clone(&cancel);
            let t = std::thread::spawn(move || {
                link_c.submit_cancellable(0x81, true, [0; 8], &[], 8, 1, Some(&cancel_c), None)
            });
            sub_rx.recv().unwrap();
            link.cancel_urb(&cancel);
            assert!(matches!(t.join().unwrap(), Err(SubmitError::Cancelled(Some(0)))));
        }
        {
            let inf = in_flight.lock().unwrap();
            assert_eq!(inf.unlinked_late.len(), MAX_UNLINKED_LATE);
            assert!(inf.unlinked_late.contains_key(&1));
            assert!(inf.pending.is_empty());
            assert!(inf.pending_unlinks.is_empty());
        }

        link.writer.lock().unwrap().next_seq = u32::MAX;
        let wrapped = link
            .submit_cancellable(0x81, true, [0; 8], &[], 8, 1, None, None)
            .unwrap();
        assert_eq!(wrapped.data, b"wrapped!");

        link.writer.lock().unwrap().next_seq = u32::MAX;
        let cancel257 = Arc::new(UrbCancelHandle::new());
        let cancel257_c = Arc::clone(&cancel257);
        let link257 = Arc::clone(&link);
        let t257 = std::thread::spawn(move || {
            link257.submit_cancellable(0x81, true, [0; 8], &[], 8, 1, Some(&cancel257_c), None)
        });
        sub_rx.recv().unwrap();
        link.cancel_urb(&cancel257);

        assert!(matches!(t257.join().unwrap(), Err(SubmitError::Io(_))));
        let reader_err = reader_handle.join().unwrap().unwrap_err();
        assert!(
            reader_err.contains("unresolved"),
            "unexpected reader termination reason: {reader_err}"
        );
        let why = dead_reason
            .lock()
            .unwrap()
            .clone()
            .expect("on_dead must fire when unlinked_late saturates");
        assert!(why.contains("unresolved"), "unexpected dead_reason: {why}");
        {
            let inf = in_flight.lock().unwrap();
            assert!(inf.pending.is_empty());
            assert!(inf.pending_unlinks.is_empty());
            assert!(inf.unlinked_late.is_empty());
        }
        assert!(matches!(
            link.submit_cancellable(0x81, true, [0; 8], &[], 8, 1, None, None),
            Err(SubmitError::Io(_))
        ));

        release_backend_tx.send(()).unwrap();
        drop(link);
        backend.join().unwrap();
    }
}
