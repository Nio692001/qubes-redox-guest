//! qubes-gui-session: start the Redox desktop in the qube's Qubes window, logged in as
//! `user`, as a Linux qube's GUI session starts without a login (Qubes GUI).
//!
//! At boot (no arguments): if Orbital is installed, run `orbital qubes-gui-session --user`
//! on its own virtual terminal; without Orbital, do nothing (the text console stays).
//! Orbital then runs `qubes-gui-session --user`, which becomes `user` (uid, gid, HOME,
//! USER, as qrexec-agent does for qvm-run) and runs the launcher (the taskbar).

use std::os::unix::process::CommandExt;
use std::process::Command;

const ORBITAL: &str = "/usr/bin/orbital";
/// Orbital built with Qubes mode (Orbital Qubes mode): each window its own Qubes window.
const ORBITAL_QUBES: &str = "/usr/bin/orbital-qubes";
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
    if !std::path::Path::new(ORBITAL).exists() {
        println!("qubes-gui-session: Orbital is not installed (qubes-pkg install orbital orbdata orbterm orbutils); text console only");
        return;
    }
    let mut cmd = if std::path::Path::new(ORBITAL_QUBES).exists() {
        println!("qubes-gui-session: starting Orbital in Qubes mode (a Qubes window per window)");
        let mut c = Command::new(ORBITAL_QUBES);
        c.env("ORBITAL_QUBES", "1");
        c
    } else {
        println!("qubes-gui-session: starting Orbital, logged in as {USER}");
        Command::new(ORBITAL)
    };
    let e = cmd.arg(&me).arg("--user").env("VT", "3").exec();
    eprintln!("qubes-gui-session: cannot run {ORBITAL}: {e}");
    std::process::exit(1);
}
