//! qubes-audio: sound from a Redox qube, played by dom0 (or the audio qube), as a Linux
//! qube's PulseAudio module module-vchan-sink does.
//!
//! Redox side: this is the `audiohw` driver that Redox's mixer, audiod, writes to: chunks
//! of 512 stereo frames, signed 16-bit little-endian at 44.1 kHz, and a blocking write paces
//! the mixer. Qubes side: dom0's pacat-simple-vchan (started for every qube whose audiovm is
//! dom0) connects as the vchan client to two ports the qube offers: 4713 carries the sound
//! to dom0, in exactly that format; 4714 carries recorded sound back and, from the qube,
//! 4-byte commands (sink cork/uncork, source start/stop).
//!
//! While dom0 isn't connected, chunks are dropped at real-time pace, so programs that play
//! sound don't stall. After about a second of silence the stream is corked (dom0 stops
//! playing silence) and uncorked at the next sound, as module-vchan-sink does when
//! PulseAudio suspends the sink. Recording isn't offered: Redox has no sound input.
use std::collections::BTreeSet;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::time::{Duration, Instant};

use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult, Socket};
use scheme_utils::{Blocking, FpathWriter};
use syscall::error::{Error, Result, EACCES, EBADF, EIO};
use syscall::schemev2::NewFdFlags;
use xen_vchan::Vchan;

const PLAY_PORT: u32 = 4713;
const REC_PORT: u32 = 4714;
const SINK_CORK: u32 = 0x0002_0000;
const SINK_UNCORK: u32 = 0x0002_0001;
/// One audiod chunk: 512 frames of 11.61 ms.
const CHUNK_TIME: Duration = Duration::from_micros(11_610);
/// Silence for this long after the last sound sent, then cork. Counted on the clock, not in
/// chunks: dom0 can take chunks faster than real time while its buffer fills.
const SILENCE_CORK: Duration = Duration::from_secs(1);
const ROOT: usize = 0;

struct AudioHw {
    tx: SyncSender<Vec<u8>>,
    next_id: usize,
    handles: BTreeSet<usize>,
}

impl SchemeSync for AudioHw {
    fn scheme_root(&mut self) -> Result<usize> {
        Ok(ROOT)
    }

    fn openat(
        &mut self,
        dirfd: usize,
        _path: &str,
        _flags: usize,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        if dirfd != ROOT || ctx.uid != 0 {
            return Err(Error::new(EACCES));
        }
        self.next_id += 1;
        self.handles.insert(self.next_id);
        Ok(OpenResult::ThisScheme {
            number: self.next_id,
            flags: NewFdFlags::empty(),
        })
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        _offset: u64,
        _flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        if !self.handles.contains(&id) {
            return Err(Error::new(EBADF));
        }
        // Blocks while the link thread is behind: that is what paces audiod.
        if self.tx.send(buf.to_vec()).is_err() {
            // The link thread is gone (its panic is in the log): fail instead of letting
            // audiod spin.
            return Err(Error::new(EIO));
        }
        Ok(buf.len())
    }

    fn fpath(&mut self, _id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        FpathWriter::with(buf, "audiohw", |_| Ok(()))
    }

    fn on_close(&mut self, id: usize) {
        self.handles.remove(&id);
    }
}

struct Link {
    play: Vchan,
    rec: Vchan,
    connected: bool,
}

fn offer() -> Option<Link> {
    let play = Vchan::server(0, &format!("data/vchan/0/{PLAY_PORT}"), 128, 8192);
    let rec = Vchan::server(0, &format!("data/vchan/0/{REC_PORT}"), 8192, 128);
    match (play, rec) {
        (Ok(play), Ok(rec)) => Some(Link {
            play,
            rec,
            connected: false,
        }),
        (Err(e), _) | (_, Err(e)) => {
            log::error!("qubes-audio: cannot offer the audio vchans: {e}");
            None
        }
    }
}

fn command(l: &mut Link, cmd: u32) {
    if l.rec.write(&cmd.to_le_bytes()) != 4 {
        log::warn!("qubes-audio: command {cmd:#x} not sent");
    }
}

fn link_thread(rx: Receiver<Vec<u8>>) {
    let mut link = offer();
    let mut retry_at = Instant::now() + Duration::from_secs(5);
    let mut next = Instant::now();
    let mut last_sound = Instant::now();
    let mut corked = false;
    let mut junk = [0u8; 512];
    for chunk in rx {
        let now = Instant::now();
        if link.is_none() && now >= retry_at {
            link = offer();
            retry_at = now + Duration::from_secs(5);
        }
        if let Some(l) = link.as_mut() {
            if !l.connected && l.play.peer_state() == 1 && l.rec.peer_state() == 1 {
                l.play.wait_connected(Duration::ZERO);
                l.rec.wait_connected(Duration::ZERO);
                l.connected = true;
                corked = false;
                last_sound = Instant::now();
                log::info!("qubes-audio: dom0 connected; sound goes to dom0");
            }
        }
        let silent = chunk.iter().all(|b| *b == 0);
        if !silent {
            last_sound = Instant::now();
        }
        let mut played = false;
        let mut gone = false;
        if let Some(l) = link.as_mut().filter(|l| l.connected) {
            // Nothing is recorded here (no source start is ever sent); drop what comes.
            while l.rec.read(&mut junk) > 0 {}
            if l.play.peer_state() != 1 {
                gone = true;
            } else if silent && last_sound.elapsed() > SILENCE_CORK {
                if !corked {
                    command(l, SINK_CORK);
                    corked = true;
                }
            } else {
                if corked {
                    command(l, SINK_UNCORK);
                    corked = false;
                }
                match l.play.send(&chunk, Duration::from_secs(2)) {
                    Ok(()) => played = true,
                    Err(e) => {
                        log::warn!("qubes-audio: {e}");
                        gone = true;
                    }
                }
            }
        }
        if gone {
            log::info!("qubes-audio: dom0 went away; offering the audio vchans again");
            link = None;
            retry_at = Instant::now();
        }
        if played {
            next = Instant::now();
        } else {
            // Nobody plays this chunk: keep real time, as a sound card would.
            let now = Instant::now();
            next = next.max(now) + CHUNK_TIME;
            std::thread::sleep(next.saturating_duration_since(now));
        }
    }
}

fn daemon(d: daemon::SchemeDaemon) -> ! {
    common::setup_logging(
        "xen",
        "qubes-audio",
        "qubes-audio",
        common::output_level(),
        common::file_level(),
    );
    // A panic message goes to stderr, which the log doesn't keep; print it too.
    std::panic::set_hook(Box::new(|info| log::error!("qubes-audio: panic: {info}")));
    let (tx, rx) = sync_channel(2);
    std::thread::spawn(move || link_thread(rx));
    let socket = Socket::create().expect("qubes-audio: cannot create the audiohw scheme");
    let mut scheme = AudioHw {
        tx,
        next_id: ROOT,
        handles: BTreeSet::new(),
    };
    let handler = Blocking::new(&socket, 16);
    d.ready_sync_scheme(&socket, &mut scheme)
        .expect("qubes-audio: cannot announce the audiohw scheme");
    log::info!(
        "qubes-audio: audiohw ready; waiting for dom0 on vchan ports {PLAY_PORT}/{REC_PORT}"
    );
    handler
        .process_requests_blocking(scheme)
        .expect("qubes-audio: scheme failed");
}

fn main() {
    common::init();
    daemon::SchemeDaemon::new(daemon);
}
