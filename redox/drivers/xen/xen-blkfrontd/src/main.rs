//! xen-blkfrontd: Xen's paravirtual disk (blkfront) for Redox, stage 2d.
//!
//! For every device/vbd/<id> in xenstore (through the xenbus scheme):
//! 1. share a ring page with the backend (grant) and make an event channel for it,
//! 2. publish ring-ref, event-channel and protocol, go to state 3 (Initialised),
//! 3. wait for the backend to reach 4 (Connected), read its size, go to 4 ourselves,
//! 4. serve the disk as `disk.xen-vbd-<id>` through driver-block, like virtio-blkd.
//!
//! I/O is one request at a time through one granted bounce page (8 sectors);
//! simple and slow on purpose, until it is proven.
//!
//! Stage 11, disks attached while the qube runs (qvm-block attach), as Linux's
//! blkfront does: `xen-blkfrontd --hotplug` watches device/vbd; for each new
//! vbd it starts `xen-blkfrontd --one <id>`, which connects that disk alone and
//! serves it as `disk.xen-vbd-<id>`. That process watches the backend's state
//! and, when the backend closes (qvm-block detach), goes to state 6 (Closed)
//! and exits, which removes the scheme.
mod ring;

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::thread::sleep;
use std::time::{Duration, Instant};

use driver_block::{Disk, DiskScheme};

use crate::ring::BlkRing;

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

/// Wait for a xenstore value to satisfy `ok`, polling every 20 ms, up to `secs`.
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
        sleep(Duration::from_millis(20));
    }
}

pub struct XenDisk {
    ring: BlkRing,
    sectors: u64,
    sector_size: u32,
}

impl Disk for XenDisk {
    fn block_size(&self) -> u32 {
        self.sector_size
    }
    fn size(&self) -> u64 {
        self.sectors * 512
    }
    async fn read(&mut self, block: u64, buffer: &mut [u8]) -> syscall::Result<usize> {
        let bs = self.sector_size as u64;
        let mut done = 0;
        while done < buffer.len() {
            let n = (buffer.len() - done).min(ring::MAX_IO);
            let sector = (block * bs + done as u64) / 512;
            self.ring.io(false, sector, &mut buffer[done..done + n])?;
            done += n;
        }
        Ok(done)
    }
    async fn write(&mut self, block: u64, buffer: &[u8]) -> syscall::Result<usize> {
        let bs = self.sector_size as u64;
        let mut done = 0;
        while done < buffer.len() {
            let n = (buffer.len() - done).min(ring::MAX_IO);
            let sector = (block * bs + done as u64) / 512;
            let mut chunk = buffer[done..done + n].to_vec();
            self.ring.io(true, sector, &mut chunk)?;
            done += n;
        }
        Ok(done)
    }
}

/// The backend's disk geometry, checked: a disk from another qube (qvm-block from sys-usb)
/// has that qube as backend. Sector size a power of two, 512 to 4096; the size in bytes
/// must fit in a u64.
fn geometry(sectors: u64, sector_size: u32) -> Result<(u64, u32), String> {
    if !(512..=4096).contains(&sector_size) || !sector_size.is_power_of_two() {
        return Err(format!("sector size {sector_size} not supported"));
    }
    if sectors.checked_mul(512).is_none() {
        return Err(format!("{sectors} sectors is more than a disk can hold"));
    }
    Ok((sectors, sector_size))
}

fn backend_path(id: &str) -> Option<String> {
    xs_read(&format!("device/vbd/{id}/backend"))
}

fn connect(id: &str) -> Result<XenDisk, String> {
    let fe = format!("device/vbd/{id}");
    let be = xs_read(&format!("{fe}/backend")).ok_or("no backend path")?;
    let be_id: u16 = xs_read(&format!("{fe}/backend-id"))
        .and_then(|v| v.parse().ok())
        .ok_or("no backend-id")?;
    let vdev: u16 = id.parse().map_err(|_| "bad vbd id")?;
    let state = xs_read(&format!("{fe}/state")).unwrap_or_default();
    log::info!("xen-blkfrontd: vbd {id}: backend {be} in d{be_id}, frontend state {state}");

    let ring = BlkRing::new(be_id, vdev).map_err(|e| format!("ring setup: {e}"))?;
    xs_write(&format!("{fe}/ring-ref"), &ring.ring_ref.to_string())
        .map_err(|e| format!("ring-ref: {e}"))?;
    xs_write(&format!("{fe}/event-channel"), &ring.port.to_string())
        .map_err(|e| format!("event-channel: {e}"))?;
    xs_write(&format!("{fe}/protocol"), "x86_64-abi").map_err(|e| format!("protocol: {e}"))?;
    xs_write(&format!("{fe}/state"), "3").map_err(|e| format!("state 3: {e}"))?;
    log::info!(
        "xen-blkfrontd: vbd {id}: ring-ref {}, event channel {}, state 3 (Initialised)",
        ring.ring_ref,
        ring.port
    );

    let bstate = wait_for(&format!("{be}/state"), 10, |v| v == "4").unwrap_or_default();
    if bstate != "4" {
        return Err(format!("backend did not connect (state {bstate:?})"));
    }
    let sectors: u64 = xs_read(&format!("{be}/sectors"))
        .and_then(|v| v.parse().ok())
        .ok_or("no sectors")?;
    let sector_size: u32 = xs_read(&format!("{be}/sector-size"))
        .and_then(|v| v.parse().ok())
        .unwrap_or(512);
    let (sectors, sector_size) = geometry(sectors, sector_size)?;
    xs_write(&format!("{fe}/state"), "4").map_err(|e| format!("state 4: {e}"))?;
    log::info!(
        "xen-blkfrontd: vbd {id}: connected, {sectors} sectors of 512 bytes ({} MiB), sector size {sector_size}",
        sectors * 512 / (1024 * 1024)
    );
    Ok(XenDisk {
        ring,
        sectors,
        sector_size,
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--hotplug") => hotplug(),
        Some("--one") => {
            let id = args.get(2).cloned().unwrap_or_default();
            daemon::Daemon::new(move |d| run(d, vec![id], true));
        }
        _ => daemon::Daemon::new(|d| {
            // Numeric order, so disk numbers follow the vdev order (xvda/hda = 0, xvdb = 1).
            let mut ids = xs_list("device/vbd");
            ids.sort_by_key(|id| id.parse::<u32>().unwrap_or(u32::MAX));
            run(d, ids, false)
        }),
    }
}

/// vbd ids already served by a disk.xen-vbd-* scheme (the boot disks).
fn served_ids() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir("/scheme") {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if let Some(rest) = n.strip_prefix("disk.xen-vbd-") {
                out.extend(rest.split('-').map(String::from));
            }
        }
    }
    out
}

/// Watch device/vbd and start a `--one` process for each vbd that appears.
fn hotplug() {
    common::setup_logging(
        "xen",
        "xen-blkfrontd",
        "xen-blkfrontd",
        common::output_level(),
        common::file_level(),
    );
    use std::os::fd::AsRawFd;
    let mut watch = match OpenOptions::new()
        .read(true)
        .open("/scheme/xenbus/watch/device/vbd")
    {
        Ok(w) => w,
        Err(e) => {
            log::warn!("xen-blkfrontd --hotplug: no watch on device/vbd: {e}");
            return;
        }
    };
    let mut queue = event::EventQueue::new().expect("xen-blkfrontd --hotplug: event queue");
    event::user_data! {
        enum Ev {
            Watch,
        }
    };
    queue
        .subscribe(
            watch.as_raw_fd() as usize,
            Ev::Watch,
            event::EventFlags::READ,
        )
        .expect("xen-blkfrontd --hotplug: subscribe");
    let mut known: Vec<String> = served_ids();
    log::info!("xen-blkfrontd --hotplug: watching device/vbd (boot disks {known:?})");
    let exe = std::env::current_exe().unwrap_or_else(|_| "/usr/bin/xen-blkfrontd".into());
    let mut seen = 0u64;
    loop {
        let mut b = [0u8; 8];
        use std::io::Read;
        let count = match watch.read(&mut b) {
            Ok(8) => u64::from_ne_bytes(b),
            _ => seen,
        };
        if count != seen {
            seen = count;
            let now = xs_list("device/vbd");
            // Forget vbds that are gone, so a later attach under the same id works.
            known.retain(|id| now.contains(id));
            for id in now {
                if known.contains(&id) {
                    continue;
                }
                // Only a fresh device: frontend state 1 (Initialising), backend ready for us.
                let fe_state = xs_read(&format!("device/vbd/{id}/state")).unwrap_or_default();
                if fe_state != "1" {
                    continue;
                }
                known.push(id.clone());
                log::info!("xen-blkfrontd --hotplug: vbd {id} attached");
                // As init starts daemons: a readiness pipe, returns once the disk is served.
                let mut cmd = std::process::Command::new(&exe);
                cmd.arg("--one").arg(&id);
                #[allow(deprecated)]
                daemon::Daemon::spawn(cmd);
                log::info!("xen-blkfrontd --hotplug: vbd {id}: started");
            }
        }
        match queue.next() {
            Some(Ok(_)) => {}
            _ => return,
        }
    }
}

fn run(daemon: daemon::Daemon, ids: Vec<String>, hot: bool) -> ! {
    common::setup_logging(
        "xen",
        "xen-blkfrontd",
        "xen-blkfrontd",
        common::output_level(),
        common::file_level(),
    );
    common::init();
    log::info!("xen-blkfrontd: vbds {ids:?}");
    if ids.is_empty() {
        log::info!("xen-blkfrontd: no PV disks offered");
        daemon.ready();
        std::process::exit(0);
    }
    let mut disks = BTreeMap::new();
    let mut names = Vec::new();
    for id in &ids {
        match connect(id) {
            Ok(mut d) => {
                // Prove the path: sector 1 of a GPT disk starts with "EFI PART".
                let mut b = vec![0u8; 4096];
                match d.ring.io(false, 0, &mut b) {
                    Ok(()) => {
                        log::info!(
                        "xen-blkfrontd: vbd {id}: sector 0 ends {:02x}{:02x}, sector 1 starts {:?}",
                        b[510], b[511], String::from_utf8_lossy(&b[512..520])
                    )
                    }
                    Err(e) => log::warn!("xen-blkfrontd: vbd {id}: first read failed: {e}"),
                }
                names.push(id.clone());
                disks.insert(disks.len() as u32, d);
            }
            Err(e) => log::warn!("xen-blkfrontd: vbd {id}: {e}"),
        }
    }
    if disks.is_empty() {
        daemon.ready();
        std::process::exit(1);
    }
    let mut scheme_name = format!("disk.xen-vbd-{}", names.join("-"));
    if hot {
        // Redox keeps a scheme name in the namespace after its daemon exits, so a
        // disk attached again under the same vbd id gets the next free name:
        // disk.xen-vbd-51840, then disk.xen-vbd-51840.2, ...
        let taken: Vec<String> = fs::read_dir("/scheme")
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default();
        let base = scheme_name.clone();
        let mut n = 1;
        while taken.contains(&scheme_name) {
            n += 1;
            scheme_name = format!("{base}.{n}");
        }
    }
    log::info!("xen-blkfrontd: serving {scheme_name}");
    let event_queue = event::EventQueue::new().unwrap();
    event::user_data! {
        enum Event {
            Scheme,
            Backend,
        }
    };
    // A hot-plugged disk follows its backend: when it closes, so do we.
    let hot_id = if hot { names.first().cloned() } else { None };
    let mut be_watch = hot_id
        .as_ref()
        .and_then(|id| backend_path(id))
        .and_then(|be| {
            OpenOptions::new()
                .read(true)
                .open(format!("/scheme/xenbus/watch/{be}/state"))
                .ok()
                .map(|w| (be, w))
        });
    let mut scheme = DiskScheme::new(
        Some(daemon),
        scheme_name,
        disks,
        &driver_block::FuturesExecutor,
    );
    event_queue
        .subscribe(
            scheme.event_handle().raw(),
            Event::Scheme,
            event::EventFlags::READ,
        )
        .unwrap();
    if let Some((_, w)) = &be_watch {
        use std::os::fd::AsRawFd;
        event_queue
            .subscribe(
                w.as_raw_fd() as usize,
                Event::Backend,
                event::EventFlags::READ,
            )
            .unwrap();
    }
    for event in event_queue {
        match event.unwrap().user_data {
            Event::Scheme => futures::executor::block_on(scheme.tick()).unwrap(),
            Event::Backend => {
                if let (Some((be, w)), Some(id)) = (&mut be_watch, &hot_id) {
                    use std::io::Read;
                    let mut b = [0u8; 8];
                    let _ = w.read(&mut b);
                    let st = xs_read(&format!("{be}/state")).unwrap_or_else(|| "gone".into());
                    if st == "5" || st == "6" || st == "gone" {
                        let _ = xs_write(&format!("device/vbd/{id}/state"), "6");
                        log::info!(
                            "xen-blkfrontd: vbd {id}: backend closing (state {st}), detached"
                        );
                        std::process::exit(0);
                    }
                }
            }
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    // the backend's geometry is checked before the disk is served.
    #[test]
    fn geometry_takes_powers_of_two_from_512_to_4096() {
        for s in [512, 1024, 2048, 4096] {
            assert_eq!(geometry(100, s), Ok((100, s)));
        }
    }

    #[test]
    fn geometry_refuses_odd_sector_sizes_and_overflow() {
        for s in [0, 100, 513, 1000, 8192, u32::MAX] {
            assert!(geometry(100, s).is_err(), "{s}");
        }
        assert!(geometry(u64::MAX / 512 + 1, 512).is_err());
        assert!(geometry(u64::MAX / 512, 512).is_ok());
    }
}
