//! qubes-gui-session: start the Redox desktop in the qube's Qubes window, logged in as
//! `user`, as a Linux qube's GUI session starts without a login (stage 14b).
//!
//! At boot (no arguments): if Orbital is installed, run `orbital qubes-gui-session --user`
//! on its own virtual terminal; without Orbital, do nothing (the text console stays).
//! Orbital then runs `qubes-gui-session --user`, which becomes `user` (uid, gid, HOME,
//! USER, as qrexec-agent does for qvm-run) and runs the launcher (the taskbar).

use std::os::unix::process::CommandExt;
use std::process::Command;

use qubes_gui::{detect_desktop_mode, DesktopMode, ORBITAL_BIN, ORBITAL_QUBES_BIN};

const LAUNCHER: &str = "/usr/bin/launcher";
const USER: &str = "user";

/// A user from /etc/passwd (Redox: name;uid;gid;gecos;home;shell): (uid, gid, home).
fn account(name: &str) -> Option<(u32, u32, String)> {
    let pw = std::fs::read_to_string("/etc/passwd").ok()?;
    pw.lines().find_map(|l| {
        let f: Vec<&str> = l.split(';').collect();
        (f.len() > 4 && f[0] == name)
            .then(|| Some((f[1].parse().ok()?, f[2].parse().ok()?, f[4].to_string())))?
    })
}

fn main() {
    let me = std::env::args()
        .next()
        .unwrap_or_else(|| "qubes-gui-session".into());
    if std::env::args().nth(1).as_deref() == Some("--user") {
        if std::env::var_os("ORBITAL_QUBES").is_some() {
            // Qubes mode: programs come up as Qubes windows when started (qvm-run, the app
            // menu); no taskbar, as a Linux qube shows no panel of its own.
            return;
        }
        let Some((uid, gid, home)) = account(USER) else {
            eprintln!("qubes-gui-session: no {USER:?} in /etc/passwd");
            std::process::exit(1);
        };
        let mut cmd = Command::new(LAUNCHER);
        cmd.env("HOME", &home)
            .env("USER", USER)
            .env("LOGNAME", USER)
            .gid(gid)
            .uid(uid);
        if std::path::Path::new(&home).is_dir() {
            cmd.current_dir(&home);
        }
        let e = cmd.exec();
        eprintln!("qubes-gui-session: cannot run {LAUNCHER}: {e}");
        std::process::exit(1);
    }
    let (bin, mut cmd) = match detect_desktop_mode() {
        DesktopMode::ConsoleOnly => {
            let reason = qubes_gui::console_only_reason().unwrap_or(
                "Orbital desktop assets are not installed (qubes-pkg install orbital orbdata orbterm orbutils)",
            );
            println!("qubes-gui-session: {reason}; text console only");
            return;
        }
        DesktopMode::OrbitalQubes => {
            println!(
                "qubes-gui-session: starting Orbital in Qubes mode (a Qubes window per window)"
            );
            let mut c = Command::new(ORBITAL_QUBES_BIN);
            c.env("ORBITAL_QUBES", "1");
            (ORBITAL_QUBES_BIN, c)
        }
        DesktopMode::OrbitalDesktop => {
            println!("qubes-gui-session: starting Orbital, logged in as {USER}");
            (ORBITAL_BIN, Command::new(ORBITAL_BIN))
        }
    };
    let e = cmd.arg(&me).arg("--user").env("VT", "3").exec();
    eprintln!("qubes-gui-session: cannot run {bin}: {e}");
    std::process::exit(1);
}
