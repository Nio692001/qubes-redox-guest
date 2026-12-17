//! qubes-private: a Redox qube's persistent storage, as on Linux qubes.
//!
//! Qubes gives every qube three disks: root (xvda: for a qube based on a
//! template, a copy of the template's root that Qubes throws away at every
//! shutdown), private (xvdb: the qube's own, kept) and volatile (xvdc). Linux
//! qubes format the private disk on first boot, mount it at /rw and keep /home
//! on it. This does the same for Redox, early at boot:
//!
//! 1. the private disk is vbd 51728, found by its id in the Xen PV disk scheme's name;
//! 2. if it's blank (first 4 KiB all zero), make a RedoxFS on it; if it holds
//!    something that isn't RedoxFS, leave it alone;
//! 3. mount it as the scheme `rw` (/scheme/rw);
//! 4. for each user directory in /home except root's: copy it onto the private
//!    disk the first time (owner, group and mode kept), then make /home/<name>
//!    a symlink to /scheme/rw/home/<name>; the original moves to
//!    /home/.<name>.skel. A qube based on a template finds the template's
//!    symlink already there; a new private disk then gets the home from
//!    /home/.<name>.skel.
//!
//! So a qube's home survives restarts, while what it changes elsewhere goes
//! with the root disk. Root's home (/home/root) stays on root, as /root does
//! on Linux.
use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SCHEME: &str = "rw";

/// The Qubes private disk: vbd 51728 (xvdb), found by its id in the scheme name
/// `disk.xen-vbd-<id>-<id>-...` (entry i serves the i-th id), never by position, so a disk
/// another qube attaches (qvm-block, other vbd ids) is never formatted or mounted as /rw
///.
const PRIVATE_VBD: &str = "51728";

fn private_disk() -> Option<String> {
    let mut names: Vec<String> = fs::read_dir("/scheme")
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("disk.xen-vbd-"))
        .collect();
    names.sort();
    for n in &names {
        let ids: Vec<&str> = n["disk.xen-vbd-".len()..].split('-').collect();
        if let Some(i) = ids.iter().position(|id| *id == PRIVATE_VBD) {
            let d = format!("/scheme/{n}/{i}");
            return Path::new(&d).exists().then_some(d);
        }
    }
    None
}

/// "redoxfs", "blank" or "other", from the first 4 KiB.
fn kind(dev: &str) -> std::io::Result<&'static str> {
    let mut b = vec![0u8; 4096];
    fs::File::open(dev)?.read_exact(&mut b)?;
    Ok(if b.starts_with(b"RedoxFS\0") {
        "redoxfs"
    } else if b.iter().all(|&x| x == 0) {
        "blank"
    } else {
        "other"
    })
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    let md = fs::symlink_metadata(from)?;
    let ft = md.file_type();
    if ft.is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(from)?, to)?;
    } else if ft.is_dir() {
        fs::create_dir(to)?;
        for e in fs::read_dir(from)? {
            let e = e?;
            copy_tree(&e.path(), &to.join(e.file_name()))?;
        }
        fs::set_permissions(to, fs::Permissions::from_mode(md.mode() & 0o7777))?;
    } else {
        fs::copy(from, to)?;
        fs::set_permissions(to, fs::Permissions::from_mode(md.mode() & 0o7777))?;
    }
    let _ = std::os::unix::fs::lchown(to, Some(md.uid()), Some(md.gid()));
    Ok(())
}

fn run() -> Result<String, String> {
    let Some(dev) = private_disk() else {
        return Ok("no private disk (vbd 51728); /home stays on root".into());
    };
    let k = kind(&dev).map_err(|e| format!("{dev}: {e}"))?;
    let mut note = String::new();
    match k {
        "redoxfs" if !Path::new(&format!("/scheme/{SCHEME}")).exists() => {
            // After qvm-volume resize the disk is bigger than the filesystem:
            // grow it (offline, before mounting), as Linux qubes grow /rw.
            match Command::new("redoxfs-resize")
                .arg(&dev)
                .arg("max")
                .stdin(Stdio::null())
                .output()
            {
                Ok(out) if String::from_utf8_lossy(&out.stdout).contains("growing by") => {
                    note = " (grown to the disk size)".into();
                }
                Ok(out) if !out.status.success() => {
                    log::info!(
                        "qubes-private: redoxfs-resize {dev}: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    );
                }
                Ok(_) => {}
                Err(e) => log::warn!("qubes-private: redoxfs-resize: {e}"),
            }
        }
        "redoxfs" => {}
        "blank" => {
            let out = Command::new("redoxfs-mkfs")
                .arg(&dev)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("redoxfs-mkfs: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "redoxfs-mkfs {dev} failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            note = " (blank: formatted)".into();
        }
        _ => {
            return Err(format!(
                "{dev} holds something other than RedoxFS; not touching it"
            ))
        }
    }
    if !Path::new(&format!("/scheme/{SCHEME}")).exists() {
        // redoxfs daemonizes; keep its output off our stdio
        Command::new("redoxfs")
            .arg(&dev)
            .arg(SCHEME)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("redoxfs: {e}"))?;
        let t = Instant::now();
        while !Path::new(&format!("/scheme/{SCHEME}")).exists() {
            if t.elapsed() > Duration::from_secs(30) {
                return Err(format!("{dev} did not mount as /scheme/{SCHEME}"));
            }
            std::thread::yield_now(); // short sleeps may not wake on Redox
        }
    }
    let home = format!("/scheme/{SCHEME}/home");
    fs::create_dir_all(&home).map_err(|e| format!("{home}: {e}"))?;
    let _ = fs::set_permissions(&home, fs::Permissions::from_mode(0o755));
    let mut moved = Vec::new();
    for e in fs::read_dir("/home").map_err(|e| format!("/home: {e}"))? {
        let e = e.map_err(|e| e.to_string())?;
        let name = e.file_name().to_string_lossy().into_owned();
        if name == "root" || name.starts_with('.') {
            continue;
        }
        let local = e.path();
        let target = Path::new(&home).join(&name);
        let skel = Path::new("/home").join(format!(".{name}.skel"));
        let md = match fs::symlink_metadata(&local) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if md.file_type().is_symlink() {
            // Set up on an earlier boot: in the template itself, or this is a qube
            // based on the template, whose root carries the template's symlink. A
            // new private disk then gets its home from the template's skeleton.
            if !target.exists() && skel.is_dir() {
                copy_tree(&skel, &target).map_err(|e| {
                    format!("copying {} to {}: {e}", skel.display(), target.display())
                })?;
                moved.push(format!("{name} (new, from the template)"));
            }
            continue;
        }
        if !md.file_type().is_dir() {
            continue;
        }
        if !target.exists() {
            copy_tree(&local, &target)
                .map_err(|e| format!("copying {} to {}: {e}", local.display(), target.display()))?;
        }
        let _ = fs::remove_dir_all(&skel);
        fs::rename(&local, &skel).map_err(|e| format!("{}: {e}", local.display()))?;
        std::os::unix::fs::symlink(&target, &local)
            .map_err(|e| format!("{}: {e}", local.display()))?;
        moved.push(name);
    }
    Ok(format!(
        "{dev} mounted at /scheme/{SCHEME}{note}; /home on it for: {}",
        if moved.is_empty() {
            "-".into()
        } else {
            moved.join(", ")
        }
    ))
}

fn main() {
    common::setup_logging(
        "xen",
        "qubes-private",
        "qubes-private",
        common::output_level(),
        common::file_level(),
    );
    // The result goes to the logging scheme (/scheme/logging/xen/qubes-private/qubes-private.log),
    // readable through qvm-run; no /var/log copy.
    match run() {
        Ok(m) => log::info!("qubes-private: {m}"),
        Err(m) => log::warn!("qubes-private: {m}"),
    }
}
