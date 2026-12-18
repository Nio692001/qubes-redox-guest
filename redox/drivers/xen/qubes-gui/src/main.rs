//! qubes-gui: the Redox desktop in a Qubes window (stage 14b).
//!
//! A display driver, like vesad, whose screen is memory granted to dom0, and a Qubes GUI
//! agent on vchan port 6000 (protocol 1.7, as qubes-gui-agent-linux speaks it). Orbital and
//! the text console draw into the display as on any screen; this daemon copies each change
//! into the shared pages and tells dom0's qubes-guid which rectangle changed (MSG_SHMIMAGE).
//! dom0 maps the pages once (MSG_WINDOW_DUMP with their grant references) and shows them
//! as one window. Keys, buttons and pointer motion from dom0 go to inputd as Orbital events.
//!
//! Threads: the main thread serves the display scheme; the agent thread owns the vchan and
//! reconnects whenever qubes-guid restarts. They share the screen pages and a damage
//! rectangle; the display thread wakes the agent through a pipe.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::dma::Dma;
use driver_graphics::kms::connector::{KmsConnectorDriver, KmsConnectorStatus};
use driver_graphics::kms::crtc::{KmsCrtc, KmsCrtcState};
use driver_graphics::kms::objects::{KmsObjectId, KmsObjects};
use driver_graphics::kms::plane::{KmsPlane, KmsPlaneState};
use driver_graphics::{Buffer, Damage, DumbBufferConfig, GraphicsAdapter, GraphicsScheme};
use event::{user_data, EventQueue};
use orbclient::{ButtonEvent, KeyEvent, MouseEvent, ScrollEvent};
use xen_vchan::{Vchan, WakeReader, Waker};

/// Screen size. dom0 offers its own screen size in the handshake, but Orbital needs the
/// size before dom0 connects (and dom0 may never connect), so it is fixed here.
const WIDTH: usize = 1280;
const HEIGHT: usize = 800;
const PAGE: usize = 4096;
const WINDOW: u32 = 1;
const PROTOCOL: u32 = 1 << 16 | 7;

// qubes-gui-protocol.h
const MSG_KEYPRESS: u32 = 124;
const MSG_BUTTON: u32 = 125;
const MSG_MOTION: u32 = 126;
const MSG_FOCUS: u32 = 128;
const MSG_CREATE: u32 = 130;
const MSG_MAP: u32 = 132;
const MSG_CONFIGURE: u32 = 134;
const MSG_SHMIMAGE: u32 = 136;
const MSG_CLOSE: u32 = 137;
const MSG_WMNAME: u32 = 141;
const MSG_KEYMAP_NOTIFY: u32 = 142;
const MSG_WMCLASS: u32 = 146;
const MSG_WINDOW_DUMP: u32 = 147;

/// The screen dom0 sees: page-sized pieces, each granted to dom0 read-only.
struct SharedScreen {
    pages: Vec<Mutex<Dma<[u8; PAGE]>>>,
    refs: Vec<u32>,
    _grants: Vec<std::fs::File>,
}

impl SharedScreen {
    fn new() -> io::Result<Self> {
        let n = (WIDTH * HEIGHT * 4).div_ceil(PAGE);
        let (mut pages, mut refs, mut grants) = (
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(n),
        );
        for _ in 0..n {
            let page = Dma::new([0u8; PAGE]).map_err(|e| io::Error::other(format!("dma: {e}")))?;
            let mut f = std::fs::File::open(format!(
                "/scheme/kernel.xen/gnttab/0/{:#x}/ro",
                page.physical()
            ))?;
            let mut s = String::new();
            io::Read::read_to_string(&mut f, &mut s)?;
            refs.push(
                s.trim()
                    .parse()
                    .map_err(|_| io::Error::other("bad grant ref"))?,
            );
            grants.push(f);
            pages.push(Mutex::new(page));
        }
        Ok(Self {
            pages,
            refs,
            _grants: grants,
        })
    }

    /// Copy rectangle `d` of `src` (WIDTH x HEIGHT pixels) into the shared pages.
    fn copy(&self, src: &[u32], d: Damage) {
        let (x, y, w, h) = (
            d.x as usize,
            d.y as usize,
            d.width as usize,
            d.height as usize,
        );
        let bytes = unsafe { std::slice::from_raw_parts(src.as_ptr() as *const u8, src.len() * 4) };
        for row in y..(y + h).min(HEIGHT) {
            let mut off = (row * WIDTH + x) * 4;
            let end = off + w.min(WIDTH - x) * 4;
            while off < end {
                let (p, po) = (off / PAGE, off % PAGE);
                let n = (end - off).min(PAGE - po);
                let mut page = self.pages[p].lock().unwrap();
                page[po..po + n].copy_from_slice(&bytes[off..off + n]);
                off += n;
            }
        }
    }
}

/// A buffer Orbital or the console draws into. Page-aligned, as vesad's: clients map it.
#[derive(Debug)]
pub struct Screen {
    ptr: std::ptr::NonNull<u32>,
    len: usize,
}

impl Screen {
    fn layout(len: usize) -> std::alloc::Layout {
        std::alloc::Layout::from_size_align((len * 4).next_multiple_of(PAGE), PAGE).unwrap()
    }
    fn new(len: usize) -> Self {
        let layout = Self::layout(len);
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) } as *mut u32;
        let ptr =
            std::ptr::NonNull::new(ptr).unwrap_or_else(|| std::alloc::handle_alloc_error(layout));
        Self { ptr, len }
    }
    fn pixels(&self) -> &[u32] {
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        unsafe { std::alloc::dealloc(self.ptr.as_ptr() as *mut u8, Self::layout(self.len)) };
    }
}

impl Buffer for Screen {
    fn size(&self) -> usize {
        self.len * 4
    }
}

#[derive(Debug)]
pub struct Connector;

impl KmsConnectorDriver for Connector {
    type State = ();
}

struct Adapter {
    shared: Arc<SharedScreen>,
    damage: Arc<Mutex<Option<Damage>>>,
    waker: Waker,
}

impl std::fmt::Debug for Adapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "qubes-gui {WIDTH}x{HEIGHT}")
    }
}

impl GraphicsAdapter for Adapter {
    type Connector = Connector;
    type Crtc = ();
    type Plane = ();
    type Buffer = Screen;
    type Framebuffer = ();

    fn name(&self) -> &'static [u8] {
        b"qubes-gui"
    }
    fn desc(&self) -> &'static [u8] {
        b"Qubes GUI"
    }
    fn init(&mut self, objects: &mut KmsObjects<Self>) {
        let (crtc, _plane) = objects.add_crtc((), (), (), (), None);
        objects.add_connector(Connector, (), &[crtc]);
    }
    fn get_unique(&self) -> String {
        "qubes-gui:0".to_string()
    }
    fn min_max_fb_size(&self) -> (u32, u32, u32, u32) {
        (0, 16384, 0, 16384)
    }
    fn dumb_buffer_config(&self) -> Option<DumbBufferConfig> {
        Some(DumbBufferConfig {
            preferred_depth: 24,
            prefer_shadow: false,
        })
    }
    fn cursor_size(&self) -> Option<(u64, u64)> {
        None
    }
    fn probe_connector(
        &mut self,
        objects: &mut KmsObjects<Self>,
        id: KmsObjectId,
    ) -> syscall::Result<()> {
        let mut connector = objects.get_connector(id)?.lock().unwrap();
        connector.connection = KmsConnectorStatus::Connected;
        connector.update_from_size(WIDTH as u32, HEIGHT as u32);
        Ok(())
    }
    fn create_dumb_buffer(&mut self, width: u32, height: u32) -> (Self::Buffer, u32) {
        (Screen::new(width as usize * height as usize), width * 4)
    }
    fn map_dumb_buffer(&mut self, buffer: &Self::Buffer) -> *mut u8 {
        buffer.ptr.as_ptr() as *mut u8
    }
    fn create_framebuffer(&mut self, _buffer: &Self::Buffer) -> Self::Framebuffer {}
    fn set_crtc(
        &mut self,
        _objects: &KmsObjects<Self>,
        crtc: &KmsCrtc<Self>,
        state: KmsCrtcState<Self>,
        _connector_ids: &[KmsObjectId],
    ) -> syscall::Result<()> {
        *crtc.state.lock().unwrap() = state;
        Ok(())
    }
    fn set_plane(
        &mut self,
        _objects: &KmsObjects<Self>,
        plane: &KmsPlane<Self>,
        new_plane_state: KmsPlaneState<Self>,
        damage: Option<Damage>,
    ) -> syscall::Result<()> {
        if let Some(fb) = &new_plane_state.fb {
            let screen: &Screen = &fb.buffer;
            if screen.len >= WIDTH * HEIGHT {
                let d = damage
                    .unwrap_or(Damage {
                        x: 0,
                        y: 0,
                        width: WIDTH as u32,
                        height: HEIGHT as u32,
                    })
                    .clip(WIDTH as u32, HEIGHT as u32);
                self.shared.copy(screen.pixels(), d);
                let mut pending = self.damage.lock().unwrap();
                *pending = Some(match *pending {
                    Some(old) => merge(old, d),
                    None => d,
                });
                drop(pending);
                self.waker.wake();
            }
        }
        *plane.state.lock().unwrap() = new_plane_state;
        Ok(())
    }
}

fn merge(a: Damage, b: Damage) -> Damage {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    let (x2, y2) = (
        (a.x + a.width).max(b.x + b.width),
        (a.y + a.height).max(b.y + b.height),
    );
    Damage {
        x,
        y,
        width: x2 - x,
        height: y2 - y,
    }
}

fn u32s(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn send(v: &mut Vchan, typ: u32, body: &[u8]) -> io::Result<()> {
    let mut m = u32s(&[typ, WINDOW, body.len() as u32]);
    m.extend_from_slice(body);
    v.send(&m, Duration::from_secs(10))
}

fn read_exact(v: &mut Vchan, buf: &mut [u8]) -> io::Result<()> {
    let mut got = 0;
    while got < buf.len() {
        let n = v.read(&mut buf[got..]);
        got += n;
        if n == 0 {
            if !v.is_open() {
                return Err(io::Error::other("qubes-guid went away"));
            }
            v.wait(Duration::from_secs(1));
        }
    }
    Ok(())
}

fn name_field(s: &str, len: usize) -> Vec<u8> {
    let mut b = s.as_bytes().to_vec();
    b.truncate(len - 1);
    b.resize(len, 0);
    b
}

/// X11 keycode (evdev + 8) to Redox scancode, as ps2d maps PS/2 set 1.
fn scancode(xkey: u32) -> u8 {
    let ev = xkey.saturating_sub(8);
    match ev {
        0x01..=0x58 => match ev {
            0x47 => orbclient::K_NUM_7,
            0x48 => orbclient::K_NUM_8,
            0x49 => orbclient::K_NUM_9,
            0x4A => orbclient::K_NUM_MINUS,
            0x4B => orbclient::K_NUM_4,
            0x4C => orbclient::K_NUM_5,
            0x4D => orbclient::K_NUM_6,
            0x4E => orbclient::K_NUM_PLUS,
            0x4F => orbclient::K_NUM_1,
            0x50 => orbclient::K_NUM_2,
            0x51 => orbclient::K_NUM_3,
            0x52 => orbclient::K_NUM_0,
            0x53 => orbclient::K_NUM_PERIOD,
            0x37 => orbclient::K_NUM_ASTERISK,
            0x54 | 0x55 => 0,
            other => other as u8,
        },
        96 => orbclient::K_ENTER,
        97 => orbclient::K_CTRL,
        98 => orbclient::K_NUM_SLASH,
        100 => orbclient::K_ALT_GR,
        102 => orbclient::K_HOME,
        103 => orbclient::K_UP,
        104 => orbclient::K_PGUP,
        105 => orbclient::K_LEFT,
        106 => orbclient::K_RIGHT,
        107 => orbclient::K_END,
        108 => orbclient::K_DOWN,
        109 => orbclient::K_PGDN,
        110 => orbclient::K_INS,
        111 => orbclient::K_DEL,
        125 => orbclient::K_LEFT_SUPER,
        126 => orbclient::K_RIGHT_SUPER,
        127 => orbclient::K_APP,
        _ => 0,
    }
}

// --- Stage 14c: a window provider (Orbital in Qubes mode) on a Unix socket. While one is
// connected, its windows are the qube's Qubes windows and the whole-screen window is hidden.

const SOCKET: &str = qubes_gui::PROVIDER_SOCKET;
/// Provider window ids are shifted by this on the vchan, clear of the screen window (1).
const PROVIDER_BASE: u32 = 0x100;
const MSG_DESTROY: u32 = 131;
const MSG_CLIPBOARD_REQ: u32 = 139;
const MSG_CLIPBOARD_DATA: u32 = 140;
const MSG_UNMAP: u32 = 133;
/// Agent -> provider: qubes-guid (re)connected, send every window again.
const MSG_RESEND: u32 = 1000;
/// Largest message body from a provider, as from qubes-guid (rx-12 G1).
const MAX_BODY: usize = 1 << 20;

enum Provider {
    Connected,
    Message(Vec<u8>),
    Gone,
}

/// The connected provider, for writing to it.
type ProviderOut = Arc<Mutex<Option<std::os::unix::net::UnixStream>>>;

fn provider_listener(
    listener: std::os::unix::net::UnixListener,
    out: ProviderOut,
    tx: std::sync::mpsc::Sender<Provider>,
    waker: Waker,
) {
    for conn in listener.incoming() {
        let Ok(mut stream) = conn else { continue };
        let Ok(writer) = stream.try_clone() else {
            continue;
        };
        *out.lock().unwrap() = Some(writer);
        log::info!("qubes-gui: window provider connected (one Qubes window per window)");
        let _ = tx.send(Provider::Connected);
        waker.wake();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 65536];
        loop {
            let n = match io::Read::read(&mut stream, &mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            buf.extend_from_slice(&chunk[..n]);
            let mut bad = false;
            while buf.len() >= 12 {
                let len = u32::from_le_bytes(buf[8..12].try_into().unwrap()) as usize;
                if len > MAX_BODY {
                    log::warn!(
                        "qubes-gui: the provider sent a {len}-byte message; disconnecting it"
                    );
                    bad = true;
                    break;
                }
                if buf.len() < 12 + len {
                    break;
                }
                let m: Vec<u8> = buf.drain(..12 + len).collect();
                let _ = tx.send(Provider::Message(m));
            }
            waker.wake();
            if bad {
                break;
            }
        }
        *out.lock().unwrap() = None;
        log::info!("qubes-gui: window provider gone; back to the whole screen");
        let _ = tx.send(Provider::Gone);
        waker.wake();
    }
}

fn to_provider(out: &ProviderOut, typ: u32, win: u32, body: &[u8]) {
    if let Some(s) = out.lock().unwrap().as_mut() {
        let mut m = u32s(&[typ, win, body.len() as u32]);
        m.extend_from_slice(body);
        let _ = io::Write::write_all(s, &m);
    }
}

struct Agent<'a> {
    shared: &'a SharedScreen,
    damage: &'a Mutex<Option<Damage>>,
    input: inputd::ProducerHandle,
    out: ProviderOut,
    rx: std::sync::mpsc::Receiver<Provider>,
    /// The root-only provider Unix socket bound successfully before daemon readiness.
    provider_available: bool,
    /// A provider is connected (its windows are shown, the screen window is not).
    active: bool,
    /// Provider windows dom0 knows about (vchan ids).
    windows: std::collections::BTreeSet<u32>,
    /// The whole-screen window is mapped on dom0's side.
    shown: bool,
    /// X keycodes passed to Redox as pressed and not yet released.
    held: [bool; 256],
}

fn show_screen(v: &mut Vchan) -> io::Result<()> {
    send(v, MSG_MAP, &u32s(&[0, 0]))?;
    send(v, MSG_SHMIMAGE, &u32s(&[0, 0, WIDTH as u32, HEIGHT as u32]))
}

/// How long to wait for `orbital-qubes` before showing the whole screen after all.
const PROVIDER_WAIT: Duration = Duration::from_secs(20);

impl Agent<'_> {
    /// Take in what the provider said while dom0 was away: only whether it is there counts.
    /// Pass one X key press or release to Redox, keeping track of what is held.
    /// A release of a key Redox doesn't hold is dropped.
    fn key(&mut self, xk: usize, pressed: bool) {
        let xk = xk & 255;
        if !pressed && !self.held[xk] {
            return;
        }
        self.held[xk] = pressed;
        let sc = scancode(xk as u32);
        if sc != 0 {
            let _ = self.input.write_event(
                KeyEvent {
                    character: '\0',
                    scancode: sc,
                    pressed,
                }
                .to_event(),
            );
        }
    }

    fn drain_idle(&mut self) {
        while let Ok(p) = self.rx.try_recv() {
            match p {
                Provider::Connected => self.active = true,
                Provider::Gone => self.active = false,
                Provider::Message(_) => {}
            }
        }
        self.windows.clear();
    }

    fn provider_events(&mut self, v: &mut Vchan) -> io::Result<()> {
        while let Ok(p) = self.rx.try_recv() {
            match p {
                Provider::Connected => {
                    if self.shown {
                        send(v, MSG_UNMAP, &[])?;
                        self.shown = false;
                    }
                    self.active = true;
                }
                Provider::Message(mut m) => {
                    let typ = u32::from_le_bytes(m[0..4].try_into().unwrap());
                    // rx-12 sec2 L8: forward to dom0 only the window messages a provider sends
                    // (Orbital's list); anything else would reach qubes-guid unchecked.
                    if !matches!(
                        typ,
                        MSG_CREATE | MSG_DESTROY | MSG_MAP | MSG_UNMAP | MSG_CONFIGURE | MSG_SHMIMAGE
                            | MSG_WMNAME | MSG_WMCLASS | MSG_WINDOW_DUMP | MSG_CLIPBOARD_DATA
                    ) {
                        log::warn!("qubes-gui: the provider sent message type {typ}; dropped");
                        continue;
                    }
                    let win = u32::from_le_bytes(m[4..8].try_into().unwrap()) + PROVIDER_BASE;
                    m[4..8].copy_from_slice(&win.to_le_bytes());
                    match typ {
                        MSG_CREATE => {
                            self.windows.insert(win);
                        }
                        MSG_DESTROY => {
                            self.windows.remove(&win);
                        }
                        _ => {}
                    }
                    v.send(&m, Duration::from_secs(10))?;
                }
                Provider::Gone => {
                    for w in std::mem::take(&mut self.windows) {
                        let mut m = u32s(&[MSG_DESTROY, w, 0]);
                        m.truncate(12);
                        v.send(&m, Duration::from_secs(10))?;
                    }
                    if self.active && !self.shown {
                        show_screen(v)?;
                        self.shown = true;
                    }
                    self.active = false;
                }
            }
        }
        Ok(())
    }

    /// One connection to qubes-guid: handshake, show the window(s), then relay until it goes.
    fn session(&mut self, v: &mut Vchan) -> io::Result<()> {
        v.send(&PROTOCOL.to_le_bytes(), Duration::from_secs(10))?;
        let mut b4 = [0u8; 4];
        read_exact(v, &mut b4)?;
        let theirs = u32::from_le_bytes(b4);
        let mut xconf = [0u8; 16];
        read_exact(v, &mut xconf)?;
        let (sw, sh) = (
            u32::from_le_bytes(xconf[0..4].try_into().unwrap()),
            u32::from_le_bytes(xconf[4..8].try_into().unwrap()),
        );
        log::info!(
            "qubes-gui: qubes-guid speaks {}.{}, its screen is {sw}x{sh}",
            theirs >> 16,
            theirs & 0xffff
        );

        let name = xen_vchan::xs_read("name").unwrap_or_else(|_| "redox".to_string());
        send(
            v,
            MSG_CREATE,
            &u32s(&[0, 0, WIDTH as u32, HEIGHT as u32, 0, 0]),
        )?;
        send(v, MSG_WMNAME, &name_field(&format!("Redox ({name})"), 128))?;
        let mut class = name_field("redox", 64);
        class.extend(name_field("Redox", 64));
        send(v, MSG_WMCLASS, &class)?;
        let mut dump = u32s(&[0, WIDTH as u32, HEIGHT as u32, 24]);
        dump.extend(u32s(&self.shared.refs));
        send(v, MSG_WINDOW_DUMP, &dump)?;
        self.drain_idle();
        self.shown = false;
        let mut waiting_since = None;
        if self.active {
            to_provider(&self.out, MSG_RESEND, 0, &[]);
            log::info!(
                "qubes-gui: windows from the provider ({} pages for the hidden screen)",
                self.shared.refs.len()
            );
        } else if qubes_gui::should_wait_for_provider(self.provider_available) {
            waiting_since = Some(std::time::Instant::now());
            log::info!(
                "qubes-gui: waiting up to {} s for Orbital in Qubes mode",
                PROVIDER_WAIT.as_secs()
            );
        } else {
            show_screen(v)?;
            self.shown = true;
            log::info!(
                "qubes-gui: window shown ({} pages shared)",
                self.shared.refs.len()
            );
        }

        let (mut left, mut middle, mut right) = (false, false, false);
        loop {
            self.provider_events(v)?;
            if let Some(t) = waiting_since {
                if self.active {
                    waiting_since = None;
                } else if t.elapsed() > PROVIDER_WAIT {
                    log::info!("qubes-gui: no window provider; showing the whole screen");
                    show_screen(v)?;
                    self.shown = true;
                    waiting_since = None;
                }
            }
            while v.data_ready() >= 12 {
                let mut untrusted_hdr = [0u8; 12];
                read_exact(v, &mut untrusted_hdr)?;
                let typ = u32::from_le_bytes(untrusted_hdr[0..4].try_into().unwrap());
                let win = u32::from_le_bytes(untrusted_hdr[4..8].try_into().unwrap());
                let len = (u32::from_le_bytes(untrusted_hdr[8..12].try_into().unwrap()) as usize)
                    .min(1 << 20);
                let mut untrusted_body = vec![0u8; len];
                read_exact(v, &mut untrusted_body)?;
                let f = |i: usize| {
                    untrusted_body
                        .get(i * 4..i * 4 + 4)
                        .map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
                };
                if typ == MSG_KEYPRESS {
                    // Keys go through inputd whatever the window: Orbital's focus follows dom0's.
                    // First drop modifiers dom0 says are no longer down: their release can go
                    // to a dom0 shortcut instead of to us (the Linux agent uses the state too).
                    let (xk, state) = (f(4) as usize & 255, f(3));
                    for (keys, mask) in [
                        ([50usize, 62], 0x1u32),
                        ([37, 105], 0x4),
                        ([64, 64], 0x8),
                        ([133, 134], 0x40),
                    ] {
                        if state & mask == 0 {
                            for k in keys {
                                if k != xk {
                                    self.key(k, false);
                                }
                            }
                        }
                    }
                    self.key(xk, f(0) == 2);
                    continue;
                }
                if typ == MSG_KEYMAP_NOTIFY {
                    // dom0's whole keyboard state (sent when the pointer enters a window):
                    // release what dom0 doesn't hold.
                    for k in 0..256 {
                        if untrusted_body.get(k / 8).map_or(0, |b| b >> (k % 8) & 1) == 0 {
                            self.key(k, false);
                        }
                    }
                    continue;
                }
                if typ == MSG_FOCUS && f(0) == 10 {
                    // FocusOut: no more keys come to this window, so nothing stays held.
                    for k in 0..256 {
                        self.key(k, false);
                    }
                }
                if typ == MSG_CLIPBOARD_REQ || typ == MSG_CLIPBOARD_DATA {
                    // The clipboard is Orbital's: only a provider (Orbital in Qubes mode) has one.
                    if self.active {
                        to_provider(
                            &self.out,
                            typ,
                            win.saturating_sub(PROVIDER_BASE),
                            &untrusted_body,
                        );
                    }
                    continue;
                }
                if win >= PROVIDER_BASE {
                    to_provider(&self.out, typ, win - PROVIDER_BASE, &untrusted_body);
                    continue;
                }
                match typ {
                    MSG_BUTTON => {
                        let pressed = f(0) == 4;
                        match f(4) {
                            1 => left = pressed,
                            2 => middle = pressed,
                            3 => right = pressed,
                            4 if pressed => {
                                let _ = self
                                    .input
                                    .write_event(ScrollEvent { x: 0, y: 1 }.to_event());
                            }
                            5 if pressed => {
                                let _ = self
                                    .input
                                    .write_event(ScrollEvent { x: 0, y: -1 }.to_event());
                            }
                            _ => {}
                        }
                        if matches!(f(4), 1..=3) {
                            let _ = self.input.write_event(
                                ButtonEvent {
                                    left,
                                    middle,
                                    right,
                                }
                                .to_event(),
                            );
                        }
                    }
                    MSG_MOTION => {
                        // Orbital takes absolute positions as 0..=65535 across the screen.
                        let x =
                            (f(0) as i32).clamp(0, WIDTH as i32 - 1) * 65535 / (WIDTH as i32 - 1);
                        let y =
                            (f(1) as i32).clamp(0, HEIGHT as i32 - 1) * 65535 / (HEIGHT as i32 - 1);
                        let _ = self.input.write_event(MouseEvent { x, y }.to_event());
                    }
                    MSG_CONFIGURE => {
                        // dom0 moved or resized the screen window; its size is fixed, so
                        // confirm the position with our size.
                        send(
                            v,
                            MSG_CONFIGURE,
                            &u32s(&[f(0), f(1), WIDTH as u32, HEIGHT as u32, 0]),
                        )?;
                    }
                    MSG_FOCUS | MSG_CLOSE => {}
                    _ => {}
                }
            }
            let pending = self.damage.lock().unwrap().take();
            if let Some(d) = pending {
                send(v, MSG_SHMIMAGE, &u32s(&[d.x, d.y, d.width, d.height]))?;
            }
            if !v.is_open() {
                return Err(io::Error::other("qubes-guid went away"));
            }
            v.wait(Duration::from_millis(500));
        }
    }
}

fn agent(
    shared: Arc<SharedScreen>,
    damage: Arc<Mutex<Option<Damage>>>,
    wake: WakeReader,
    waker: Waker,
    provider_socket: Option<std::os::unix::net::UnixListener>,
) {
    let input = inputd::ProducerHandle::new().expect("qubes-gui: no input producer");
    let out: ProviderOut = Arc::new(Mutex::new(None));
    let (tx, rx) = std::sync::mpsc::channel();
    let provider_available = provider_socket.is_some();
    if let Some(listener) = provider_socket {
        let out = out.clone();
        std::thread::spawn(move || provider_listener(listener, out, tx, waker));
    } else {
        drop(tx);
    }
    let mut a = Agent {
        shared: &shared,
        damage: &damage,
        input,
        out,
        rx,
        provider_available,
        active: false,
        windows: Default::default(),
        shown: false,
        held: [false; 256],
    };
    loop {
        let mut v = match Vchan::server(0, "data/vchan/0/6000", 4096, 4096) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("qubes-gui: vchan: {e}");
                std::thread::sleep(Duration::from_secs(5));
                continue;
            }
        };
        let _ = v.watch(&wake);
        if !v.wait_connected(Duration::from_secs(365 * 24 * 3600)) {
            continue;
        }
        log::info!("qubes-gui: qubes-guid connected");
        if let Err(e) = a.session(&mut v) {
            log::warn!("qubes-gui: {e}; waiting for qubes-guid again");
        }
        // Everything changed for the next qubes-guid.
        *damage.lock().unwrap() = Some(Damage {
            x: 0,
            y: 0,
            width: WIDTH as u32,
            height: HEIGHT as u32,
        });
    }
}

fn main() {
    common::init();
    daemon::Daemon::new(daemon);
}

fn daemon(daemon: daemon::Daemon) -> ! {
    common::setup_logging(
        "xen",
        "qubes-gui",
        "qubes-gui",
        common::output_level(),
        common::file_level(),
    );
    let shared =
        Arc::new(SharedScreen::new().expect("qubes-gui: cannot share the screen with dom0"));
    let damage = Arc::new(Mutex::new(None));
    let (wake_r, waker) = xen_vchan::waker().expect("qubes-gui: waker");
    // Only root: the provider gets every key and the clipboard, and Orbital, the one
    // provider, runs as root. Bind before daemon.ready() so qubes-gui-session can connect
    // immediately without racing the agent thread (rx-12 G1).
    let provider_socket = match qubes_gui::bind_provider_listener(std::path::Path::new(SOCKET)) {
        Ok(listener) => Some(listener),
        Err(e) => {
            log::error!("qubes-gui: cannot listen securely on {SOCKET}: {e}");
            None
        }
    };
    {
        let (shared, damage) = (shared.clone(), damage.clone());
        let waker = waker.clone();
        std::thread::spawn(move || agent(shared, damage, wake_r, waker, provider_socket));
    }

    let mut scheme = GraphicsScheme::new(
        Adapter {
            shared,
            damage,
            waker,
        },
        qubes_gui::DISPLAY_SCHEME.to_owned(),
        qubes_gui::DISPLAY_IS_EARLY_FB,
    );
    user_data! {
        enum Source {
            Scheme,
        }
    }
    let event_queue: EventQueue<Source> = EventQueue::new().expect("qubes-gui: event queue");
    event_queue
        .subscribe(
            scheme.event_handle().raw(),
            Source::Scheme,
            event::EventFlags::READ,
        )
        .unwrap();
    log::info!("qubes-gui: {WIDTH}x{HEIGHT} display, waiting for qubes-guid on vchan port 6000");
    daemon.ready();
    let all = [Source::Scheme];
    for event in all
        .into_iter()
        // A signal (a stop and continue, a child exiting) interrupts the wait with EINTR;
        // that is not an error, so wait again instead of taking the display down.
        .chain(event_queue.filter_map(|e| match e {
            Ok(e) => Some(e.user_data),
            Err(err) if err.errno() == syscall::EINTR => None,
            Err(err) => panic!("qubes-gui: event: {err}"),
        }))
    {
        match event {
            Source::Scheme => scheme.tick().expect("qubes-gui: scheme"),
        }
    }
    panic!();
}
