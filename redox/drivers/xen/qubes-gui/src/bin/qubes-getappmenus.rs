//! qubes.GetAppmenus for Redox (appmenu integration): the qube's programs for the Qubes app menu.
//!
//! Sends what a Linux qube's script sends: every `.desktop` file under
//! `$HOME/.local/share/applications`, `/usr/local/share/applications` and
//! `/usr/share/applications`, as `<file id>.desktop:<Key>=<Value>` lines from its
//! `[Desktop Entry]` section, with `Exec` replaced by `qubes-desktop-run <file id>.desktop`
//! (dom0 starts the program with qubes.StartApp), and a blank line after each file.
//! Files with `NoDisplay=true` or the Screensaver category are left out, as on Linux.

use std::path::Path;

fn entry(file_id: &str, text: &str) -> Option<String> {
    let mut in_entry = false;
    let mut e = String::new();
    for line in text.lines() {
        let l = line.trim_end();
        if l.starts_with('[') {
            if in_entry {
                break;
            }
            if l.eq_ignore_ascii_case("[desktop entry]") {
                in_entry = true;
                continue;
            }
            return None;
        }
        if !in_entry || l.starts_with('#') || !l.contains('=') {
            continue;
        }
        let key = l.split('=').next().unwrap_or("").trim();
        let compact: String = l.chars().filter(|c| !c.is_whitespace()).collect();
        if compact == "NoDisplay=true" || compact == "Categories=Screensaver;" {
            return None;
        }
        if key == "Exec" {
            e += &format!("{file_id}:Exec=qubes-desktop-run {file_id}\n");
        } else {
            e += &format!("{file_id}:{l}\n");
        }
    }
    in_entry.then_some(e)
}

fn walk(dir: &Path, prefix: &str, out: &mut String) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<_> = rd.flatten().collect();
    names.sort_by_key(|e| e.file_name());
    for e in names {
        let name = e.file_name().to_string_lossy().to_string();
        let path = e.path();
        if path.is_dir() {
            walk(&path, &format!("{prefix}{name}-"), out);
        } else if name.ends_with(".desktop") {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Some(e) = entry(&format!("{prefix}{name}"), &text) {
                    out.push_str(&e);
                    out.push('\n');
                }
            }
        }
    }
}

fn main() {
    let mut dirs = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(format!("{home}/.local/share/applications"));
    }
    dirs.push("/usr/local/share/applications".to_string());
    dirs.push("/usr/share/applications".to_string());
    let mut out = String::new();
    for d in dirs {
        walk(Path::new(&d), "", &mut out);
    }
    print!("{out}");
}
