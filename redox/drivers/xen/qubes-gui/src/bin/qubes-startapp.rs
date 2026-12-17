//! qubes.StartApp for Redox (appmenu integration): start a program from its `.desktop` file, as the
//! Qubes app menu asks (`qubes.StartApp+<file id without .desktop>`).
//!
//! Looks the id up as qubes.GetAppmenus names files (subdirectories joined with `-`), takes
//! `Exec` from `[Desktop Entry]`, drops the field codes (`%f`, `%u`, ...), and starts the
//! program in the background with no input or output, so the call returns at once and the
//! program keeps running (it shows its own Qubes window).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn find(dir: &Path, prefix: &str, id: &str) -> Option<PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let path = e.path();
        if path.is_dir() {
            if let Some(p) = find(&path, &format!("{prefix}{name}-"), id) {
                return Some(p);
            }
        } else if let Some(stem) = name.strip_suffix(".desktop") {
            if format!("{prefix}{stem}") == id {
                return Some(path);
            }
        }
    }
    None
}

/// The `[Desktop Entry]` value of `key`.
fn value(text: &str, key: &str) -> Option<String> {
    let mut in_entry = false;
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_entry = l.eq_ignore_ascii_case("[desktop entry]");
            continue;
        }
        if in_entry {
            if let Some((k, v)) = l.split_once('=') {
                if k.trim() == key {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

/// Split an Exec line into words (double quotes group), without field codes.
fn words(exec: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut any) = (false, false);
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            '\\' if quoted => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            '%' => match chars.next() {
                Some('%') => cur.push('%'),
                _ => {} // %f %F %u %U %i %c %k ...: nothing to pass from a menu
            },
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out.retain(|w| !w.is_empty());
    out
}

/// A menu click on a halted qube calls this as soon as qrexec is up, which can be
/// before Orbital is: a program started then finds no display and quits. So wait
/// (up to 30 s) for Orbital's scheme when Orbital is installed.
fn wait_for_desktop() {
    if !Path::new("/usr/bin/orbital").exists() {
        return;
    }
    for _ in 0..300 {
        let up = std::fs::read_dir("/scheme")
            .map(|d| d.flatten().any(|e| e.file_name() == "orbital"))
            .unwrap_or(true);
        if up {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

fn main() {
    let Some(id) = std::env::args().nth(1) else {
        eprintln!("This service requires an argument");
        std::process::exit(1);
    };
    let mut dirs = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(format!("{home}/.local/share/applications"));
    }
    dirs.push("/usr/local/share/applications".to_string());
    dirs.push("/usr/share/applications".to_string());
    let Some(path) = dirs.iter().find_map(|d| find(Path::new(d), "", &id)) else {
        println!("{id} not found in {}", dirs.join(":"));
        std::process::exit(1);
    };
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let Some(exec) = value(&text, "Exec") else {
        println!("{} has no Exec line", path.display());
        std::process::exit(1);
    };
    let w = words(&exec);
    let Some((prog, args)) = w.split_first() else {
        println!("{}: empty Exec line", path.display());
        std::process::exit(1);
    };
    wait_for_desktop();
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(dir) = value(&text, "Path") {
        cmd.current_dir(dir);
    } else if let Ok(home) = std::env::var("HOME") {
        cmd.current_dir(home);
    }
    if let Err(e) = cmd.spawn() {
        println!("cannot start {prog}: {e}");
        std::process::exit(1);
    }
}
