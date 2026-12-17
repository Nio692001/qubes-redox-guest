//! qubesdb-agent: the QubesDB client of a Redox qube.
//!
//! dom0 runs a qubesdb daemon for every qube, serving a vchan on port 111; the
//! qube is the client. Messages are a 72-byte header (type u8, path [u8; 64]
//! NUL-padded, 3 bytes padding, data length u32 little-endian) and the data.
//! The client sends MULTIREAD and gets every entry as RESP_MULTIREAD, ending
//! with an empty path; later dom0 sends WRITE and RM, each answered with OK.
//! (Protocol as in Qubes's qubesdb and in mirage-qubes' independent client.)
//!
//! From the database it sets up the network (/qubes-ip, /qubes-gateway,
//! /qubes-netmask, /qubes-primary-dns): the address with a prefix wide enough
//! that the gateway and DNS servers are on-link (Redox's routing table wants a
//! directly reachable gateway; the network qube answers ARP for them), then the
//! default route via the gateway and the DNS server. If qubesdb cannot be
//! reached within 30 s it falls back to the address Qubes writes into the vif
//! backend in xenstore (the stage 3 stopgap).
//!
//! Stage 11, as Linux's qubes-early-vm-config does: the qube's name from /name
//! becomes the hostname (/etc/hostname), and qvm-service switches
//! (/qubes-service/<name> = 1 or 0) become files /var/run/qubes-service/<name>,
//! kept up to date while the qube runs.
//!
//! Stage 14: the keyboard layout. dom0 writes its layout to /keyboard-layout as
//! "layout+variant+options" (e.g. "gb++", "us+dvorak+"; the qube's keyboard_layout
//! setting); it becomes inputd's keymap at boot and whenever dom0 changes it, as Linux's
//! GUI agent does with setxkbmap. Redox has six keymaps; any other layout stays US.
//!
//! Redox Sprint 2: the timezone. dom0 writes the qube's zone name to
//! /qubes-timezone (e.g. "America/Los_Angeles"); the matching TZif file from
//! /usr/share/zoneinfo is copied to /etc/localtime, which relibc reads. A name that
//! isn't a plain zone path, or has no file, leaves /etc/localtime as it is.
//!
//! the qube's own feature requests. qvm-features-request leaves `key=value` writes in
//! /var/run/qubes/qdb-out (root only); they go to dom0's qubesdb as /features-request/<key>,
//! where dom0's qubes.FeaturesRequest handler reads them as untrusted input (as on Linux).
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use xen_vchan::{xs_read, Vchan};

const QDB_CMD_WRITE: u8 = 1;
const QDB_CMD_MULTIREAD: u8 = 2;
const QDB_CMD_RM: u8 = 4;
const QDB_RESP_OK: u8 = 7;
const QDB_RESP_MULTIREAD: u8 = 11;
const QDB_PORT: u32 = 111;
const HDR: usize = 72;

fn header(ty: u8, path: &str, len: u32) -> [u8; HDR] {
    let mut h = [0u8; HDR];
    h[0] = ty;
    let p = path.as_bytes();
    let n = p.len().min(63);
    h[1..1 + n].copy_from_slice(&p[..n]);
    h[68..72].copy_from_slice(&len.to_le_bytes());
    h
}

/// Read exactly `buf.len()` bytes. With `nudge`, re-send an event every second
/// while nothing arrives (used while waiting for an answer: the request's event
/// may have merged with the connect event on the server side).
fn recv_exact(v: &mut Vchan, buf: &mut [u8], timeout: Duration, nudge: bool) -> Result<(), String> {
    let start = Instant::now();
    let mut last = Instant::now();
    let mut got = 0;
    while got < buf.len() {
        let n = v.read(&mut buf[got..]);
        got += n;
        if n == 0 {
            if v.peer_state() == 0 {
                return Err("qubesdb closed the channel".into());
            }
            if start.elapsed() > timeout {
                return Err("qubesdb timed out".into());
            }
            if nudge && last.elapsed() > Duration::from_secs(1) {
                v.notify_peer();
                last = Instant::now();
            }
            v.wait(Duration::from_millis(200));
        } else {
            last = Instant::now();
        }
    }
    Ok(())
}

fn recv_msg(
    v: &mut Vchan,
    timeout: Duration,
    nudge: bool,
) -> Result<(u8, String, Vec<u8>), String> {
    let mut h = [0u8; HDR];
    recv_exact(v, &mut h, timeout, nudge)?;
    let untrusted_path_end = h[1..65].iter().position(|&c| c == 0).unwrap_or(64);
    let untrusted_path = String::from_utf8_lossy(&h[1..1 + untrusted_path_end]).to_string();
    let untrusted_len = u32::from_le_bytes(h[68..72].try_into().unwrap()) as usize;
    if untrusted_len > 1 << 20 {
        return Err(format!("qubesdb message of {untrusted_len} bytes"));
    }
    let mut data = vec![0u8; untrusted_len];
    recv_exact(v, &mut data, timeout, nudge)?;
    Ok((h[0], untrusted_path, data))
}

fn send_msg(v: &mut Vchan, ty: u8, path: &str, data: &[u8]) -> Result<(), String> {
    let mut m = header(ty, path, data.len() as u32).to_vec();
    m.extend_from_slice(data);
    v.send(&m, Duration::from_secs(10))
        .map_err(|e| e.to_string())
}

fn netcfg(path: &str, value: &str) -> Result<(), String> {
    OpenOptions::new()
        .write(true)
        .open(format!("/scheme/netcfg/{path}"))
        .and_then(|mut f| f.write_all(value.as_bytes()))
        .map_err(|e| format!("{path}: {e}"))
}

/// programs resolve names through relibc, which reads the nameserver from /etc/net/dns,
/// not from netcfg; so the file gets Qubes's DNS too (as a Linux qube's resolv.conf does).
/// Written to a temporary file and renamed, so a reader never sees half a line.
fn write_dns_file(path: &str, dns: Ipv4Addr) -> Result<(), String> {
    let tmp = format!("{path}.qubesdb-tmp");
    fs::write(&tmp, format!("{dns}\n"))
        .and_then(|_| fs::rename(&tmp, path))
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("{path}: {e}")
        })
}

/// Address, prefix that puts `gateway` and `dns` on-link, default route, DNS.
fn common_prefix(a: Ipv4Addr, b: Ipv4Addr) -> u32 {
    (u32::from(a) ^ u32::from(b)).leading_zeros()
}

fn configure(
    ip: Ipv4Addr,
    netmask: Option<Ipv4Addr>,
    gateway: Option<Ipv4Addr>,
    dns: Option<Ipv4Addr>,
    source: &str,
) {
    let start = Instant::now();
    while fs::metadata("/scheme/netcfg/ifaces/eth0/addr/set").is_err() {
        if start.elapsed() > Duration::from_secs(30) {
            log::warn!("qubesdb-agent: no eth0 after 30 s");
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    // eth0's prefix covers the gateway (netstack's route/add needs a gateway an existing
    // route reaches). When that prefix also holds the DNS address (10.139.1.x in a test environment), a
    // /32 route via the gateway keeps DNS off the link: only a netvm with a route there
    // answers an ARP for it (shown 2026-12-03 with the test platform's stand-in sinks).
    let _ = netmask;
    let mut prefix = 32;
    if let Some(gw) = gateway {
        prefix = common_prefix(ip, gw);
    }
    let mut steps = vec![("ifaces/eth0/addr/set", format!("{ip}/{prefix}\n"))];
    if let Some(gw) = gateway {
        steps.push(("route/add", format!("default via {gw}")));
        let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) };
        for d in [dns].into_iter().flatten() {
            if d != gw && u32::from(d) & mask == u32::from(ip) & mask {
                steps.push(("route/add", format!("{d}/32 via {gw}")));
            }
        }
    }
    if let Some(d) = dns {
        steps.push(("resolv/nameserver", d.to_string()));
    }
    for (path, value) in &steps {
        if let Err(e) = netcfg(path, value) {
            log::warn!("qubesdb-agent: {e}");
        }
    }
    if let Some(d) = dns {
        if let Err(e) = write_dns_file("/etc/net/dns", d) {
            log::warn!("qubesdb-agent: {e}");
        }
    }
    log::info!(
        "qubesdb-agent: network from {source}: eth0 {ip}/{prefix}, gateway {}, DNS {}",
        gateway.map(|g| g.to_string()).unwrap_or("-".into()),
        dns.map(|d| d.to_string()).unwrap_or("-".into())
    );
}

/// The stage 3 stopgap: Qubes's address from the vif backend in xenstore.
const SERVICE_DIR: &str = "/var/run/qubes-service";

/// One qvm-service switch: the file exists while the service is enabled.
fn set_service(name: &str, value: &[u8]) {
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        return;
    }
    let f = format!("{SERVICE_DIR}/{name}");
    if value.first() == Some(&b'1') {
        let _ = fs::write(&f, b"");
    } else {
        let _ = fs::remove_file(&f);
    }
}

/// dom0's keyboard layout to one of inputd's keymaps (inputd's KeymapKind numbers).
fn keymap_for(layout: &str) -> (usize, &'static str) {
    let first = layout.split(',').next().unwrap_or("");
    let mut parts = first.split('+');
    let lay = parts.next().unwrap_or("").trim();
    let variant = parts
        .next()
        .unwrap_or("")
        .split(',')
        .next()
        .unwrap_or("")
        .trim();
    match (lay, variant) {
        ("us", "dvorak") => (2, "dvorak"),
        ("us", _) => (0, "us"),
        ("gb", _) => (1, "gb"),
        ("fr", "bepo") => (4, "bepo"),
        ("fr", _) => (3, "azerty"),
        ("it", _) => (5, "it"),
        _ => (0, ""),
    }
}

/// A zone name as dom0 writes it: path parts of letters, digits, '_', '+', '-',
/// never empty, '.' or '..' (no way out of /usr/share/zoneinfo).
fn tz_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.starts_with('-')
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '+' || c == '-')
        })
}

fn set_timezone(untrusted_value: &[u8]) {
    let name = String::from_utf8_lossy(untrusted_value)
        .trim_end_matches('\0')
        .trim()
        .to_string();
    if !tz_name_ok(&name) {
        log::warn!(
            "qubesdb-agent: timezone {name:?} is not a zone name; /etc/localtime left as it is"
        );
        return;
    }
    let src = format!("/usr/share/zoneinfo/{name}");
    if !fs::metadata(&src).map(|m| m.is_file()).unwrap_or(false) {
        log::warn!("qubesdb-agent: timezone {name}: no {src}; /etc/localtime left as it is");
        return;
    }
    match fs::copy(&src, "/etc/localtime") {
        Ok(_) => log::info!("qubesdb-agent: timezone {name}"),
        Err(e) => log::warn!("qubesdb-agent: timezone {name}: /etc/localtime: {e}"),
    }
}

fn set_keyboard(value: &[u8]) {
    let layout = String::from_utf8_lossy(value)
        .trim_end_matches('\0')
        .trim()
        .to_string();
    if layout.is_empty() {
        return;
    }
    let (n, name) = keymap_for(&layout);
    let name = if name.is_empty() {
        log::warn!("qubesdb-agent: keyboard layout {layout:?} has no Redox keymap; using us");
        "us"
    } else {
        name
    };
    match inputd::ControlHandle::new().and_then(|mut h| h.activate_keymap(n)) {
        Ok(_) => log::info!("qubesdb-agent: keyboard layout {layout:?}: keymap {name}"),
        Err(e) => {
            log::warn!("qubesdb-agent: keyboard layout {layout:?}: cannot set keymap {name}: {e}")
        }
    }
}

/// Hostname and service switches from the database (boot snapshot).
fn apply_config(db: &BTreeMap<String, Vec<u8>>) {
    if let Some(name) = db.get("/name") {
        let name = String::from_utf8_lossy(name)
            .trim_end_matches('\0')
            .trim()
            .to_string();
        if !name.is_empty()
            && fs::read_to_string("/etc/hostname")
                .map(|h| h.trim() != name)
                .unwrap_or(true)
        {
            match fs::write("/etc/hostname", format!("{name}\n")) {
                Ok(()) => log::info!("qubesdb-agent: hostname {name}"),
                Err(e) => log::warn!("qubesdb-agent: /etc/hostname: {e}"),
            }
        }
    }
    let _ = fs::create_dir_all(SERVICE_DIR);
    if let Ok(rd) = fs::read_dir(SERVICE_DIR) {
        for e in rd.flatten() {
            let _ = fs::remove_file(e.path());
        }
    }
    let mut on = Vec::new();
    for (k, v) in db.range("/qubes-service/".to_string()..) {
        let Some(name) = k.strip_prefix("/qubes-service/") else {
            break;
        };
        set_service(name, v);
        if v.first() == Some(&b'1') {
            on.push(name.to_string());
        }
    }
    log::info!(
        "qubesdb-agent: services on: {}",
        if on.is_empty() {
            "(none)".to_string()
        } else {
            on.join(" ")
        }
    );
    if let Some(k) = db.get("/keyboard-layout") {
        set_keyboard(k);
    }
    match db.get("/qubes-timezone") {
        Some(t) => set_timezone(t),
        None => log::info!("qubesdb-agent: no /qubes-timezone in qubesdb"),
    }
}

fn fallback() {
    let Ok(be) = xs_read("device/vif/0/backend") else {
        return;
    };
    let Some(ip) = xs_read(&format!("{be}/ip"))
        .ok()
        .and_then(|v| v.split_whitespace().next().and_then(|a| a.parse().ok()))
    else {
        log::info!(
            "qubesdb-agent: no qubesdb and no address in xenstore; leaving the network to DHCP"
        );
        return;
    };
    let q = Ipv4Addr::new(10, 139, 1, 1);
    configure(
        ip,
        None,
        Some(q),
        Some(q),
        "xenstore (qubesdb not reachable)",
    );
}

fn main() {
    common::setup_logging(
        "xen",
        "qubesdb-agent",
        "qubesdb-agent",
        common::output_level(),
        common::file_level(),
    );
    common::init();
    let domid = xs_read("domid").unwrap_or_default();
    let path = format!("/local/domain/0/data/vchan/{domid}/{QDB_PORT}");
    let start = Instant::now();
    let mut v = loop {
        match Vchan::client(0, &path) {
            Ok(v) => break v,
            Err(e) if start.elapsed() > Duration::from_secs(30) => {
                log::error!("qubesdb-agent: no qubesdb vchan at {path}: {e}");
                fallback();
                return;
            }
            Err(_) => std::thread::sleep(Duration::from_secs(1)),
        }
    };
    let mut db: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let snapshot = (|| -> Result<(), String> {
        send_msg(&mut v, QDB_CMD_MULTIREAD, "", &[])?;
        loop {
            let (ty, p, data) = recv_msg(&mut v, Duration::from_secs(20), true)?;
            match ty {
                QDB_RESP_MULTIREAD if p.is_empty() => return Ok(()),
                QDB_RESP_MULTIREAD => {
                    db.insert(p, data);
                }
                other => return Err(format!("unexpected message {other} during multiread")),
            }
        }
    })();
    if let Err(e) = snapshot {
        log::error!("qubesdb-agent: {e}");
        fallback();
        return;
    }
    let get = |k: &str| {
        db.get(k).map(|v| {
            String::from_utf8_lossy(v)
                .trim_end_matches('\0')
                .trim()
                .to_string()
        })
    };
    let ip4 = |k: &str| get(k).and_then(|v| v.parse::<Ipv4Addr>().ok());
    log::info!(
        "qubesdb-agent: connected to qubesdb at {path}: {} entries, name {:?}",
        db.len(),
        get("/name").unwrap_or_default()
    );
    apply_config(&db);
    let _ = ip4;
    let mut applied = net_values(&db);
    match applied {
        (Some(ip), netmask, gateway, dns) => configure(ip, netmask, gateway, dns, "qubesdb"),
        _ => log::info!("qubesdb-agent: no /qubes-ip in qubesdb (no netvm?)"),
    }
    // dom0 writes the network keys again when a net qube is set while the qube runs (also
    // when it had none at start): apply them once the writes have settled.
    let mut net_dirty: Option<Instant> = None;
    // Stay connected: acknowledge dom0's updates so its side never stalls, and pass on the
    // qube's own feature requests (qvm-features-request) between them.
    let _ = fs::create_dir_all("/var/run/qubes");
    let _ = fs::remove_dir_all(OUTBOX);
    let _ = fs::create_dir_all(OUTBOX);
    let _ = fs::set_permissions(OUTBOX, fs::Permissions::from_mode(0o700));
    loop {
        if v.data_ready() == 0 {
            if net_dirty.is_some_and(|t| t.elapsed() >= Duration::from_secs(1)) {
                net_dirty = None;
                let now = net_values(&db);
                if now != applied {
                    // A different net qube (or none): drop the old default route and the old
                    // DNS host route first, so the new ones aren't added beside them.
                    if applied.0.is_some() {
                        let _ = netcfg("route/rm", "0.0.0.0/0");
                        if let Some(d) = applied.3 {
                            let _ = netcfg("route/rm", &format!("{d}/32"));
                        }
                    }
                    match now {
                        (Some(ip), netmask, gateway, dns) => configure(
                            ip,
                            netmask,
                            gateway,
                            dns,
                            "qubesdb (set while running)",
                        ),
                        _ => log::info!("qubesdb-agent: network keys removed (net qube unset)"),
                    }
                    applied = now;
                }
            }
            if let Err(e) = flush_outbox(&mut v, &mut db) {
                log::warn!("qubesdb-agent: {e}");
                return;
            }
            if v.data_ready() == 0 {
                if v.peer_state() == 0 {
                    log::warn!("qubesdb-agent: qubesdb closed the channel");
                    return;
                }
                v.wait(Duration::from_millis(500));
            }
            continue;
        }
        match recv_msg(&mut v, Duration::from_secs(30), false) {
            Ok(msg) => {
                if NET_KEYS.contains(&msg.1.as_str()) {
                    net_dirty = Some(Instant::now());
                }
                let _ = handle(&mut v, &mut db, msg);
            }
            Err(e) => {
                log::warn!("qubesdb-agent: {e}");
                return;
            }
        }
    }
}

/// One message from dom0 while connected. Returns the path when it is dom0's OK to a write of ours.
fn handle(
    v: &mut Vchan,
    db: &mut BTreeMap<String, Vec<u8>>,
    msg: (u8, String, Vec<u8>),
) -> Option<String> {
    match msg {
        (QDB_CMD_WRITE, p, data) => {
            if let Some(name) = p.strip_prefix("/qubes-service/") {
                set_service(name, &data);
            }
            if p == "/keyboard-layout" {
                set_keyboard(&data);
            }
            if p == "/qubes-timezone" {
                set_timezone(&data);
            }
            db.insert(p.clone(), data);
            let _ = send_msg(v, QDB_RESP_OK, &p, &[]);
            None
        }
        (QDB_CMD_RM, p, _) => {
            if let Some(name) = p.strip_prefix("/qubes-service/") {
                set_service(name, b"0");
            }
            if p.ends_with('/') {
                db.retain(|k, _| !k.starts_with(&p));
            } else {
                db.remove(&p);
            }
            let _ = send_msg(v, QDB_RESP_OK, &p, &[]);
            None
        }
        (QDB_RESP_OK, p, _) => Some(p),
        (ty, p, _) => {
            log::info!("qubesdb-agent: ignoring message {ty} for {p:?}");
            None
        }
    }
}

/// The qubesdb keys the network comes from.
const NET_KEYS: [&str; 4] = [
    "/qubes-ip",
    "/qubes-netmask",
    "/qubes-gateway",
    "/qubes-primary-dns",
];

type NetValues = (
    Option<Ipv4Addr>,
    Option<Ipv4Addr>,
    Option<Ipv4Addr>,
    Option<Ipv4Addr>,
);

fn net_values(db: &BTreeMap<String, Vec<u8>>) -> NetValues {
    let ip4 = |k: &str| {
        db.get(k).and_then(|v| {
            String::from_utf8_lossy(v)
                .trim_end_matches('\0')
                .trim()
                .parse::<Ipv4Addr>()
                .ok()
        })
    };
    (
        ip4(NET_KEYS[0]),
        ip4(NET_KEYS[1]),
        ip4(NET_KEYS[2]),
        ip4(NET_KEYS[3]),
    )
}

/// Where qvm-features-request leaves the qube's own writes (root only): `<id>.req` holds the
/// path, a newline and the value; the answer is `<id>.res` (ok, refused or timeout).
const OUTBOX: &str = "/var/run/qubes/qdb-out";

/// The only writes passed on to dom0's qubesdb: feature requests, as Linux's
/// qvm-features-request makes them. dom0 treats them as untrusted and decides what to keep.
fn request_ok(path: &str, value: &[u8]) -> bool {
    path.len() <= 63
        && value.len() <= 3072
        && path.strip_prefix("/features-request/").is_some_and(|k| {
            !k.is_empty()
                && k.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        })
}

fn flush_outbox(v: &mut Vchan, db: &mut BTreeMap<String, Vec<u8>>) -> Result<(), String> {
    let Ok(rd) = fs::read_dir(OUTBOX) else {
        return Ok(());
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".req"))
        .collect();
    names.sort();
    for n in names {
        let f = format!("{OUTBOX}/{n}");
        let body = fs::read(&f).unwrap_or_default();
        let _ = fs::remove_file(&f);
        let res = format!("{OUTBOX}/{}.res", n.trim_end_matches(".req"));
        let (path, value) = match body.iter().position(|&c| c == b'\n') {
            Some(i) => (
                String::from_utf8_lossy(&body[..i]).to_string(),
                body[i + 1..].to_vec(),
            ),
            None => (String::new(), Vec::new()),
        };
        if !request_ok(&path, &value) {
            log::warn!("qubesdb-agent: refused a local write to {path:?}");
            let _ = fs::write(&res, b"refused\n");
            continue;
        }
        send_msg(v, QDB_CMD_WRITE, &path, &value)?;
        let start = Instant::now();
        let mut acked = false;
        while !acked && start.elapsed() < Duration::from_secs(10) {
            let msg = recv_msg(v, Duration::from_secs(10), true)?;
            acked = handle(v, db, msg).as_deref() == Some(path.as_str());
        }
        log::info!(
            "qubesdb-agent: wrote {path} to dom0's qubesdb: {}",
            if acked { "ok" } else { "no answer" }
        );
        let _ = fs::write(&res, if acked { "ok\n" } else { "timeout\n" });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn feature_request_paths() {
        for ok in [
            "/features-request/qrexec",
            "/features-request/supported-rpc.qubes.WaitForRunningSystem",
            "/features-request/os-version",
        ] {
            assert!(super::request_ok(ok, b"1"), "{ok}");
        }
        for bad in [
            "/features-request/",
            "/features-request/a/b",
            "/features-request/a b",
            "/qubes-ip",
            "/name",
            "/features-request/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ] {
            assert!(!super::request_ok(bad, b"1"), "{bad:?}");
        }
        assert!(!super::request_ok("/features-request/x", &[0u8; 3073]));
    }
    #[test]
    fn timezone_names() {
        for ok in [
            "America/Los_Angeles",
            "UTC",
            "Etc/GMT+8",
            "America/Argentina/Buenos_Aires",
            "Etc/GMT-14",
        ] {
            assert!(super::tz_name_ok(ok), "{ok}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "../../etc/passwd",
            "America/../../x",
            "America//X",
            "./UTC",
            "-x",
            "Europe/Lon don",
            "a\nb",
        ] {
            assert!(!super::tz_name_ok(bad), "{bad:?}");
        }
    }
}
